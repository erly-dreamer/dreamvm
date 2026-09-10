//! DREAM workspace maintenance commands.
//!
//! Subcommands:
//! - `preflight`         : run the full local CI sweep: fmt, build, clippy,
//!   strict release-prerequisite validation, the pinned launcher differential,
//!   the `--cfg acceptance` clippy pass over `dreamvm-acceptance` (the
//!   cfg-gated harnesses the default clippy never compiles), test, the JIT
//!   `unsafe-jit` stages, the skewed-feature composition, and the full
//!   `just gate` integrity set (check-layers, check-bif-duplicates,
//!   check-shim-callers, check-runtime-shims, check-compat-matrix,
//!   check-slice-5b-census,
//!   check-doc-style, surface-inventory, fixture/oracle checks, external Rust
//!   consumers, and native SDK lints).
//! - `check-preflight-prerequisites`: run only the strict, read-only
//!   environment check (pinned tools, offline Hex fixtures, nextest, PTY
//!   support) that `preflight` applies after preparing dependencies. Useful
//!   after setting up or changing a machine.
//! - `check-sdk-consumer`: compile the standalone projects that exercise
//!   `dreamvm-native` with no direct dependencies on implementation crates.
//! - `boot-aot-inventory`: turn one exact successful JSON load transcript,
//!   one reference runtime manifest, and ordered runtime/application archives
//!   into a deterministic self-hashed offline AOT coverage packet.
//! - `native-text-corpus`: traverse a canonical boot plus named BEAM
//!   population through the real text-artifact diagnostic and emit a
//!   deterministic self-hashed budget packet.
//! - `capture-native-code`: compile one exact raw-BEAM entry through matched
//!   static and live Cranelift producers and persist their strict diagnostics.
//! - `inspect-native-code`: render one exact native diagnostic definition
//!   and disassemble its captured x86_64 GNU/Linux machine bytes.
//! - `check-supervised-counter`: assemble and test the Elixir supervision
//!   example.
//! - `check-erlang-interop`: assemble the checked Erlang-and-Rust example,
//!   run the resulting executable without source files or language tools, and
//!   compile two development revisions through its embedded runtime.
//! - `check-native-extension`: assemble the checked BIF/resource/config
//!   example and run the resulting executable without source files or tools.
//! - `check-ported-nif`: run one unchanged Elixir NIF wrapper against
//!   its Rustler implementation on stock BEAM and its linked DREAM-native port.
//! - `check-gleam-interop`: assemble the checked Gleam-and-Rust example, run
//!   it without source files or language tools, and compile two development
//!   revisions using only its BEAM tool entries.
//! - `check-layers`      : enforce the layered-architecture rule (ADR 0001).
//! - `gen-fixtures`      : recompile `.beam` fixtures from sources under
//!   `crates/dreamvm-test-fixtures/sources/` via the mise-pinned OTP toolchain
//!   and write provenance.
//! - `gen-bif-oracle`    : FULL regenerator: drive `apply(erlang,'F',[Args])`
//!   per entry through the pinned OTP and rewrite the committed BIF oracle from
//!   OTP's actual output. Process BIFs (oracle_tag) are the curated carve-out
//!   (see ADR 0008).
//! - `gen-counters-oracle`: regenerate `counters_oracle.toml` by driving each
//!   entry's `otp_expr` (fresh counter ref + mutate + deterministic scalar
//!   projection: a cell value via get/2, or size / maps:size of info/1) through
//!   the pinned OTP and authoring `expected_value` from OTP. Covers new/2 (both
//!   `[atomics]` and `[write_concurrency]` kinds), get/add/sub/put (negative
//!   deltas + 64-bit wrap), and info/1 map shape. Curated carve-outs: the two
//!   info/1 `memory` entries + the four `badarg` exception entries (see ADR
//!   0008).
//! - `gen-interp-oracle` : FULL regenerator: load each committed `.beam`
//!   fixture into the pinned OTP, evaluate `Fixture:Function(Args)`, and rewrite
//!   the committed interp oracle from OTP's actual output (ADR 0008).
//! - `gen-loader-oracle` : FULL regenerator: project module, export, and
//!   function-table metadata from pinned OTP's `beam_disasm:file/1` over a
//!   small set of committed `.beam` fixtures (ADR 0008).
//! - `gen-process-oracle`: PARTIAL regenerator: drive each entry's `otp_expr`
//!   through the pinned OTP, rewrite the deterministic subset of the committed
//!   process-lifecycle oracle from OTP's actual output, and read the
//!   non-deterministic subset through verbatim.
//! - `gen-messaging-oracle`: capture the OTP mailbox messages the
//!   `dreamvm-messaging` differential uses as one ETF transcript. `--verify`
//!   compares a stable protocol projection because runtime pids, refs, node
//!   names, and connection ids are intentionally opaque.
//! - `gen-gc-oracle`     : FULL regenerator for the gc_stress oracle: drive
//!   each of the 4 entries' `otp_expr` (inlined gc_stress recurrence) through
//!   the pinned OTP and rewrite the committed gc_stress_oracle.toml. The
//!   gc_accounting oracle is curated (DREAM-internal structural invariants, not
//!   OTP-comparable byte-for-byte). The `gen-all-oracles` sweep runs the
//!   gc_stress regenerator in verify-only mode (ADR 0008).
//! - `gen-lists-oracle`  : FULL regenerator: drive `apply(lists,'F',[Args])`
//!   per entry through the pinned OTP and rewrite the committed lists:* oracle
//!   from OTP's actual output. Higher-order entries (`ho_only`) are the curated
//!   carve-out: their `fun` argument is not in the TOML, so their values are
//!   read through verbatim.
//! - `gen-maps-oracle`   : FULL regenerator: drive each entry's `otp_expr`
//!   through the pinned OTP and rewrite the committed maps:* oracle from OTP's
//!   actual output.
//! - `gen-persistent-term-oracle`: PARTIAL regenerator: drive each entry's
//!   `otp_expr` through the pinned OTP, rewrite the deterministic subset of the
//!   committed persistent_term:* oracle from OTP's actual output, and read the
//!   non-deterministic subset through verbatim.
//! - `gen-code-server-oracle`: PARTIAL regenerator for the committed
//!   code-server oracle. Authors the 3 driveable code: BIF entries
//!   (which/is_loaded classification projections) from the pinned OTP; the
//!   mechanism entries (two-version model, boot-script parser, purge) are
//!   curated.
//! - `gen-ets-oracle`    : PARTIAL regenerator: drive each entry's `otp_expr`
//!   through the pinned OTP, rewrite the deterministic subset of the committed
//!   ETS oracle from OTP's actual output, and read the non-deterministic subset
//!   through verbatim.
//! - `gen-crypto-oracle` : FULL regenerator: drive every committed
//!   `crypto:hash/2`, `crypto:hash_xof/3`, and `crypto:mac/4` call through the
//!   pinned OTP and rewrite the committed crypto oracle from OTP's actual
//!   output.
//! - `gen-asn1-oracle`   : FULL regenerator: rewrite the committed
//!   dreamvm-bif-asn1 oracle by driving OTP's asn1rt_nif NIF
//!   (encode_per_complete/1, decode_ber_tlv/1, encode_ber_tlv/1). The
//!   provenance carries the command.
//! - `gen-pg-oracle`     : spot-check the committed pg oracle against a live
//!   single-node pg scope on the pinned OTP. Verifies get_members,
//!   get_local_members, which_groups, and the non-atom/unknown-scope error
//!   shapes (badarg vs function_clause), plus the join/3 arg-validation reasons
//!   (function_clause / {nolocal, _}) that expose two H1-routed divergences.
//! - `gen-application-oracle`: PARTIAL regenerator for the committed
//!   application oracle (in dreamvm/tests/oracles): authors the deterministic
//!   app-not-loaded / set_env round-trip subset from the pinned OTP; curates the
//!   state-dependent rest (which_applications, version strings, ENOENT errors).
//!   The gen-all-oracles sweep runs it in verify-only mode (ADR 0008).
//! - `gen-logger-oracle` : spot-check the committed dreamvm-logging level
//!   oracle against the pinned OTP via logger:compare_levels/2 + the allow set.
//! - `gen-distribution-oracle`: run the committed ETF round-trip suite, the
//!   reproducible half of the distribution oracle. Handshake nonces are not
//!   reproducible, so no static wire-byte oracle is generated; live-node
//!   conformance is the `tests/live_node.rs` integration test (gated on
//!   `TEST_ERL_SNAME`).
//! - `gen-zlib-oracle`   : PARTIAL regenerator: drive each compression
//!   entry's `input_hex` through the pinned OTP and rewrite the committed
//!   zlib:* oracle's `compressed_hex` fields from OTP's actual binary output.
//!   Error entries are read through verbatim.
//! - `gen-zstd-oracle`   : FULL regenerator: drive the pinned OTP's `zstd`
//!   module over every committed entry and author the frame bytes, frame
//!   header projection, parameter reads, and dictionary ids from what OTP
//!   returned. The `gen-all-oracles` sweep runs it in verify-only mode.
//! - `gen-exception-oracle`: FULL regenerator: rewrite the committed
//!   exception oracle from the pinned OTP (matching `gen-asn1-oracle`): each
//!   entry's reason is captured from
//!   `try <expr> catch Class:R -> io:format("~p~n",[R]) end`, so the committed
//!   value is OTP's actual output, not a transcription. Covers all
//!   ten exception-raising scenarios (badarg, badarith, badmatch,
//!   function_clause, case_clause, if_clause, undef, badfun, badarity,
//!   system_limit). The `gen-all-oracles` sweep runs it in verify-only mode
//!   (regenerate-in-memory + byte-compare, no write). See ADR 0008.
//! - `gen-trace-oracle`  : the systematized ADR-0008 trace differential
//!   (observability O7). Runs a curated set of trace scenarios (call / return /
//!   message / procs / timestamp variants / dbg-smoke) under the pinned OTP via
//!   an embedded escript, captures the exact tracer-message sequence, normalizes
//!   it (pids/refs -> `$pid`/`$ref`; the `{trace_ts,...}` timestamp element ->
//!   `$ts_now`/`$ts_mono`/`$ts_strict` shape placeholders), and verifies the
//!   committed oracle (`crates/dreamvm-sched/tests/oracles/trace_oracle.toml`)
//!   matches the live OTP. `--write` regenerates the oracle from the live
//!   capture (audited regeneration). The DREAM half of the differential replays
//!   the same scenarios and asserts against this oracle in
//!   `dreamvm-sched/tests/trace_oracle.rs`.
//! - `check-trace-oracle`: OTP-free provenance check for the trace oracle:
//!   the committed `[provenance].otp_version` matches the `mise.toml` pin, every
//!   scenario names an existing fixture `.beam`, and no `events` block is empty.
//!   Wired into `just gate` (no toolchain required), mirroring
//!   `check-fixture-provenance`.
//! - `gen-jiffy-oracle`  : FULL regenerator for the committed jiffy oracle.
//!   jiffy is a community NIF (not OTP-bundled), so the pinned reference is the
//!   real jiffy NIF built from source at tag 2.0.1 (git clone + cc). Drives each
//!   driveable entry's `jiffy_expr` through the live NIF and authors
//!   `expected_value` from its output. Curated carve-outs: the two object-to-map
//!   decode entries (DREAM diverges from jiffy by design) and every exception
//!   entry (value-only harness). Skips gracefully when git/cc/mise are
//!   unavailable. `gen-all-oracles` runs the read-only verify path.
//! - `gen-all-oracles`   : run every individual gen-X-oracle's READ-ONLY
//!   verify path (regenerate in memory, byte-compare against the committed
//!   file, write nothing) and aggregate results into a single pass/fail report.
//!   All OTP-backed oracles are attempted regardless of earlier failures.
//!   Useful for pre-tag verification (Z4) and CI.
//! - `verify-fixtures`   : verify that every committed `.erl` source matches
//!   its recorded sha256 in `.provenance.toml`. Read-only; safe for CI.
//!   Reports mismatches (source edited without re-running gen-fixtures).
//! - `verify-fixtures-deep [STEM ...]`: recompile Erlang fixtures through the
//!   pinned pipeline and byte-compare them with the committed `.beam` files.
//!   Read-only and intentionally opt-in because a full run starts hundreds of
//!   compiler processes.
//! - `verify-otp-fixtures`: byte-compare each committed `otp/<mod>.beam`
//!   against the pinned OTP install's copy (OTP-pin drift check).
//! - `check-fixture-provenance`: for every `.beam` in the fixture directories,
//!   assert a provenance entry exists and the `.erl` source SHA-256 matches the
//!   recorded hash. Beam-centric complement to `verify-fixtures` (which is
//!   provenance-centric). Wired into `just gate`.
//! - `refresh-fixture-provenance`: recompute the SHA-256 of every `.erl`
//!   source and update `.provenance.toml` without recompiling any `.beam`.
//!   OTP toolchain not required. It accepts new pre-compiled fixtures and
//!   recipe-generated fixtures, but refuses changed, previously recorded
//!   Erlang sources because a hash-only refresh cannot prove the bytecode.
//! - `normalize-fixture-paths`: strip machine/slot-specific absolute source
//!   paths from committed Elixir `.beam` fixtures by rewriting the `Dbgi`,
//!   `Docs`, `CInf`, and `Attr` chunks to carry the in-tree relative source
//!   path. Run after `elixirc`; `module_md5` is preserved (those chunks are
//!   outside `beam_lib:md5_chunks/0`). Idempotent.
//! - `check-bif-duplicates`: walk the inventory-collected BIFs and the
//!   static `PROCESS_BIF_REGISTRY`, assert each `(module, name, arity)` triple
//!   appears exactly once. Duplicate `#[bif]` annotations (the `crc32` clash
//!   pattern) are reported with the MFA. Wired into `just gate` for fast-fail
//!   before commits land.
//! - `check-shim-callers`: walk workspace source files and report any direct
//!   call to a `bif_*_shim` function outside `BIF_REGISTRY` /
//!   `PROCESS_BIF_REGISTRY` field initialisers, the macro crate, and test
//!   files. The correct pattern for intra-crate cross-BIF chaining is to call
//!   `bif_X_inner` instead. Wired into `just gate`.
//! - `check-runtime-shims`: enforce ADR 0048's strict temporary runtime-shim
//!   ledger schema, source-marker grammar, globally unique IDs, exact tracked
//!   source paths, and marker-row bijection. Wired into `just gate`.
//! - `check-facade-aliases`: assert `dreamvm-rustler-shim`'s hidden
//!   `__private` module exports every name the macro expansions reach through
//!   it -- the `::dreamvm_*::` paths `dreamvm-bif-macro` rewrites onto it plus
//!   the `::rustler::__private::` paths `dreamvm-rustler-macros` emits
//!   directly. A Rustler crate can name no other route into DREAM, so a
//!   missing re-export breaks every ported NIF crate and nothing that an
//!   ordinary build compiles. Wired into `just gate`.
//! - `check-compat-matrix`: cross-check `docs/reference/beam-compat-matrix.md` against
//!   the BIF inventory. Reports missing matrix rows (module has BIFs but no
//!   entry), stale rows (matrix claims native BIFs but none are registered),
//!   and status mismatches (matrix says `auto-loaded`/`unimplemented` but
//!   native BIFs exist). Wired into `just gate`.
//! - `check-doc-links`: every `docs/**.md` path named in tracked source must
//!   exist. Catches a documentation move or deletion that left a code
//!   reference behind, which a markdown link checker cannot see. Files allowed
//!   to still carry dangling references are listed with a reason in
//!   `crates/xtask/doc-links-baseline.txt`; that ledger only shrinks. Wired
//!   into `just gate`.
//! - `check-doc-style`: enforce the double-hyphen rule on the documentation
//!   ladder (`docs/` plus the top-level `*.md` files): `--` is not a separator
//!   or an em-dash substitute there. CLI flags, code blocks, code spans, table
//!   rules and link targets are exempt; `crates/` is out of scope entirely.
//!   Files allowed to still carry violations are listed with a reason in
//!   `crates/xtask/doc-style-baseline.txt`, a ledger that only shrinks. Wired
//!   into `just gate`.
//! - `surface-inventory [--write]`: renders
//!   `docs/reference/rust-sdk/surface-inventory.md` from the shipped surface (the
//!   `#[bif]` attributes + their `stability:` tags, the interpreter's
//!   `INTERCEPTS` table, and `dreamvm-native`'s re-export tree) and, without
//!   `--write`, fails if the committed page has drifted or if any first-party
//!   verb / SDK module ships untiered.
//! - `bif-gap-sweep`    : enumerate BIF MFAs called by OTP modules on disk
//!   that DREAM does not yet implement and are not autoloadable, grouped by
//!   called module. Developer report (plain stdout), not a gate.
//! - `check-process-exit-callers`: reject scheduler process-removal call
//!   sites that bypass owner revocation. Wired into `just gate`.
//! - `check-feature-skew`: compile the feature compositions a shipped consumer
//!   requests but workspace unification never produces, so a same-named
//!   feature cannot drift out of step across a crate boundary. Wired into
//!   `just gate`.
//! - `check-test-deadlines`: reject a test whose own wall-clock budget sums
//!   past the `cargo nextest` cap that applies to it, which makes the cap's
//!   `SIGKILL` win and the test's own diagnostic unreachable. Wired into
//!   `just gate`.
//! - `check-toolchain-resolution`: reject bare-name BEAM engine spawns,
//!   which can silently resolve to DREAM's own compatibility entries. Wired
//!   into `just gate`.
//! - `check-build-locks`: reject a committed `dream.build.lock` whose
//!   resolution no longer matches the workspace's. Resolves each assembled
//!   dependency graph without assembling it, so a moved dependency edge fails
//!   in seconds instead of one worked-example stage at a time. Wired into
//!   `just gate`.
//! - `prune-worktrees`     : remove stale `.claude/worktrees/agent-*`
//!   worktrees and their `/tmp/dream-wt-*` build caches. Default strategy:
//!   merged-into-main detection (zero unmerged commits). Optional TTL mode via
//!   `--ttl-days N`. Always safe to run with `--dry-run` first.
//! - `install`             : produce the OTP-compatible DREAM install tree
//!   under `~/.local/share/dream/<vsn>/` (`bin/dreamvm`, DREAM compatibility
//!   links, an external-EPMD shim, erts links, and OTP_VERSION). Requires a
//!   prior `cargo build --release -p dreamvm-cli`. Options: `--prefix <DIR>`
//!   (default `~/.local/share/dream`) and `--vsn <VERSION>` (default from
//!   workspace `Cargo.toml`). See `scripts/epmd_shim.sh` and
//!   `docs/guides/install.md` for the OTP-style release-tree workflow.

use std::collections::{HashMap, HashSet};
use std::process::{self, Command};
use std::time::Instant;

use cargo_metadata::{DependencyKind, MetadataCommand};

mod bif_gap_sweep;
mod boot_aot_inventory;
mod capture_native_code;
mod check_bif_duplicates;
mod check_build_locks;
mod check_compat_matrix;
mod check_doc_links;
mod check_doc_style;
mod check_facade_aliases;
mod check_feature_skew;
mod check_process_exit_callers;
mod check_runtime_shims;
mod check_shim_callers;
mod check_slice_5b_census;
mod check_test_deadlines;
mod check_toolchain_resolution;
mod corpus;
mod ecosystem;
mod fixtures;
mod inspect_native_code;
mod install;
mod mfa_set;
mod native_text_corpus;
mod normalize_fixture_paths;
mod oracle;
mod otp_matrix;
mod preflight;
mod prune_worktrees;
mod reaper;
mod regen_canonical;
mod surface_inventory;
mod upstream_corpus;
mod version_stamps;

fn main() {
    // Before anything is spawned. `xtask` starts BEAM emulators that survive
    // an interrupted harness; the reaper is what makes Ctrl+C and `kill` take
    // the whole tree with them. See `reaper`.
    reaper::install();

    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("preflight") => exit_on_err(cmd_preflight()),
        Some("check-preflight-prerequisites") => {
            exit_on_err(preflight::check_release_prerequisites())
        }
        Some("check-sdk-consumer") => exit_on_err(cmd_check_sdk_consumer()),
        Some("boot-aot-inventory") => {
            let remaining = args.collect::<Vec<_>>();
            exit_on_err(boot_aot_inventory::cmd_boot_aot_inventory(&remaining))
        }
        Some("native-text-corpus") => {
            let remaining = args.collect::<Vec<_>>();
            exit_on_err(native_text_corpus::cmd_native_text_corpus(&remaining))
        }
        Some("capture-native-code") => {
            let remaining = args.collect::<Vec<_>>();
            exit_on_err(capture_native_code::cmd_capture_native_code(&remaining))
        }
        Some("inspect-native-code") => {
            let remaining = args.collect::<Vec<_>>();
            exit_on_err(inspect_native_code::cmd_inspect_native_code(&remaining))
        }
        Some("check-supervised-counter") => exit_on_err(cmd_check_supervised_counter()),
        Some("check-erlang-interop") => exit_on_err(cmd_check_erlang_interop()),
        Some("check-native-extension") => exit_on_err(cmd_check_native_extension()),
        Some("check-ported-nif") => exit_on_err(cmd_check_ported_nif()),
        Some("check-gleam-interop") => exit_on_err(cmd_check_gleam_interop()),
        Some("check-layers") => exit_on_err(cmd_check_layers()),
        Some("gen-fixtures") => {
            let force = args.any(|a| a == "--force");
            exit_on_err(fixtures::cmd_gen_fixtures(force))
        }
        Some("verify-fixtures") => exit_on_err(fixtures::cmd_verify_fixtures()),
        Some("verify-fixtures-deep") => {
            let filters = args.collect::<Vec<_>>();
            exit_on_err(fixtures::cmd_verify_fixtures_deep(&filters))
        }
        Some("verify-otp-fixtures") => exit_on_err(fixtures::cmd_verify_otp_fixtures()),
        Some("check-fixture-provenance") => exit_on_err(fixtures::cmd_check_fixture_provenance()),
        Some("check-version-stamps") => exit_on_err(version_stamps::check()),
        Some("refresh-fixture-provenance") => {
            exit_on_err(fixtures::cmd_refresh_fixture_provenance())
        }
        Some("normalize-fixture-paths") => {
            let remaining: Vec<String> = args.collect();
            exit_on_err(normalize_fixture_paths::cmd_normalize_fixture_paths(
                &remaining,
            ))
        }
        Some("gen-bif-oracle") => exit_on_err(oracle::gen_bif_oracle()),
        Some("gen-counters-oracle") => exit_on_err(oracle::gen_counters_oracle()),
        Some("gen-interp-oracle") => exit_on_err(oracle::gen_interp_oracle()),
        Some("gen-loader-oracle") => exit_on_err(oracle::gen_loader_oracle()),
        Some("gen-process-oracle") => exit_on_err(oracle::gen_process_oracle()),
        Some("gen-messaging-oracle") => {
            if args.any(|arg| arg == "--verify") {
                exit_on_err(oracle::verify_messaging_oracle())
            } else {
                exit_on_err(oracle::gen_messaging_oracle())
            }
        }
        Some("gen-gc-oracle") => exit_on_err(oracle::gen_gc_oracle()),
        Some("gen-lists-oracle") => exit_on_err(oracle::gen_lists_oracle()),
        Some("gen-maps-oracle") => exit_on_err(oracle::gen_maps_oracle()),
        Some("gen-persistent-term-oracle") => exit_on_err(oracle::gen_persistent_term_oracle()),
        Some("gen-code-server-oracle") => exit_on_err(oracle::gen_code_server_oracle()),
        Some("gen-ets-oracle") => exit_on_err(oracle::gen_ets_oracle()),
        Some("gen-crypto-oracle") => exit_on_err(oracle::gen_crypto_oracle()),
        Some("gen-asn1-oracle") => exit_on_err(oracle::gen_asn1_oracle()),
        Some("gen-pg-oracle") => exit_on_err(oracle::gen_pg_oracle()),
        Some("gen-application-oracle") => exit_on_err(oracle::gen_application_oracle()),
        Some("gen-logger-oracle") => exit_on_err(oracle::gen_logger_oracle()),
        Some("gen-distribution-oracle") => exit_on_err(oracle::gen_distribution_oracle()),
        Some("gen-exception-oracle") => exit_on_err(oracle::gen_exception_oracle()),
        Some("gen-trace-oracle") => {
            let remaining: Vec<String> = args.collect();
            exit_on_err(oracle::gen_trace_oracle(&remaining))
        }
        Some("check-trace-oracle") => exit_on_err(oracle::check_trace_oracle()),
        Some("gen-zlib-oracle") => exit_on_err(oracle::gen_zlib_oracle()),
        Some("gen-zstd-oracle") => exit_on_err(oracle::gen_zstd_oracle()),
        Some("gen-jiffy-oracle") => exit_on_err(oracle::gen_jiffy_oracle()),
        Some("gen-all-oracles") => exit_on_err(oracle::gen_all_oracles()),
        Some("regen-canonical") => exit_on_err(regen_canonical::regen()),
        Some("bif-gap-sweep") => exit_on_err(bif_gap_sweep::cmd_bif_gap_sweep()),
        Some("check-bif-duplicates") => {
            exit_on_err(check_bif_duplicates::cmd_check_bif_duplicates())
        }
        Some("check-compat-matrix") => exit_on_err(check_compat_matrix::cmd_check_compat_matrix()),
        Some("check-doc-links") => exit_on_err(check_doc_links::cmd_check_doc_links()),
        Some("check-doc-style") => exit_on_err(check_doc_style::cmd_check_doc_style()),
        Some("check-shim-callers") => exit_on_err(check_shim_callers::cmd_check_shim_callers()),
        Some("check-runtime-shims") => exit_on_err(check_runtime_shims::cmd_check_runtime_shims()),
        Some("check-slice-5b-census") => {
            let write = args.any(|arg| arg == "--write");
            exit_on_err(check_slice_5b_census::cmd_check_slice_5b_census(write))
        }
        Some("check-process-exit-callers") => {
            exit_on_err(check_process_exit_callers::cmd_check_process_exit_callers())
        }
        Some("check-facade-aliases") => {
            exit_on_err(check_facade_aliases::cmd_check_facade_aliases())
        }
        Some("check-feature-skew") => exit_on_err(check_feature_skew::cmd_check_feature_skew()),
        Some("check-test-deadlines") => {
            exit_on_err(check_test_deadlines::cmd_check_test_deadlines())
        }
        Some("check-toolchain-resolution") => {
            exit_on_err(check_toolchain_resolution::cmd_check_toolchain_resolution())
        }
        Some("check-build-locks") => exit_on_err(check_build_locks::cmd_check_build_locks()),
        Some("ecosystem") => {
            let action = args.next();
            let name = args.next();
            let selector = args.next();
            exit_on_err(ecosystem::cmd_ecosystem(
                action.as_deref(),
                name.as_deref(),
                selector.as_deref(),
            ))
        }
        Some("check-ecosystem-anchors") => exit_on_err(ecosystem::check_anchors()),
        Some("corpus-run-all") => {
            let mut jobs = None;
            let mut only = None;
            while let Some(flag) = args.next() {
                match flag.as_str() {
                    "--jobs" => jobs = args.next().and_then(|v| v.parse().ok()),
                    "--only" => only = args.next(),
                    _ => {}
                }
            }
            exit_on_err(corpus::cmd_corpus_run_all(jobs, only.as_deref()))
        }
        Some("corpus-regen-all") => {
            let mut jobs = None;
            let mut only = None;
            let mut rerecord = false;
            while let Some(flag) = args.next() {
                match flag.as_str() {
                    "--jobs" => jobs = args.next().and_then(|v| v.parse().ok()),
                    "--only" => only = args.next(),
                    "--rerecord" => rerecord = true,
                    _ => {}
                }
            }
            exit_on_err(corpus::cmd_corpus_regen_all(
                jobs,
                only.as_deref(),
                rerecord,
            ))
        }
        Some("corpus-coverage") => {
            let check = args.next().as_deref() == Some("--check");
            exit_on_err(corpus::cmd_corpus_coverage(check))
        }
        Some("check-corpus-classification") => {
            exit_on_err(corpus::cmd_check_corpus_classification())
        }
        Some("corpus-status") => {
            let arg = args.next();
            let check = arg.as_deref() == Some("--check");
            // A bare word is a corpus name; `--check` is the integrity mode and
            // never narrows (see `cmd_corpus_status`).
            let only = if check { None } else { arg };
            exit_on_err(corpus::cmd_corpus_status(check, only.as_deref()))
        }
        Some("corpus") => {
            let rest: Vec<String> = args.collect();
            exit_on_err(corpus::cmd_corpus(&rest))
        }
        Some("upstream-corpus") => {
            let action = args.next();
            let name = args.next();
            exit_on_err(upstream_corpus::cmd_upstream_corpus(
                action.as_deref(),
                name.as_deref(),
            ))
        }
        Some("surface-inventory") => {
            let write = args.any(|a| a == "--write");
            exit_on_err(surface_inventory::cmd_surface_inventory(write))
        }
        Some("prune-worktrees") => {
            let remaining: Vec<String> = args.collect();
            exit_on_err(prune_worktrees::cmd_prune_worktrees(&remaining))
        }
        Some("install") => {
            let remaining: Vec<String> = args.collect();
            exit_on_err(install::cmd_install(&remaining))
        }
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
    eprintln!();
    eprintln!("subcommands:");
    eprintln!("  preflight         run the full local CI sweep");
    eprintln!(
        "  check-preflight-prerequisites verify pinned tools, offline Hex fixtures, nextest, and PTY support"
    );
    eprintln!("  check-sdk-consumer compile and run external Rust SDK consumers");
    eprintln!("  boot-aot-inventory project one exact boot module population offline");
    eprintln!("  native-text-corpus emit one exact native text budget corpus packet");
    eprintln!("  capture-native-code capture matched static and live native diagnostics");
    eprintln!("  inspect-native-code inspect one exact native diagnostic definition");
    eprintln!("  check-supervised-counter assemble and test the Elixir supervision example");
    eprintln!("  check-erlang-interop assemble and run the Erlang and Rust example");
    eprintln!("  check-native-extension assemble and run the Rust BIF example");
    eprintln!("  check-ported-nif compare a Rustler NIF with its DREAM-native port");
    eprintln!("  check-gleam-interop assemble and run the Gleam and Rust example");
    eprintln!("  check-layers      enforce the layered-architecture rule");
    eprintln!("  gen-fixtures      recompile .beam fixtures via the mise-pinned OTP");
    eprintln!("  gen-bif-oracle     regenerate the BIF oracle from pinned OTP (full)");
    eprintln!("  gen-counters-oracle regenerate the counters:* oracle from pinned OTP (full)");
    eprintln!("  gen-interp-oracle  regenerate the interp oracle from pinned OTP (full)");
    eprintln!("  gen-loader-oracle  regenerate the loader projection from pinned OTP (full)");
    eprintln!(
        "  gen-process-oracle regenerate the process-lifecycle oracle's deterministic subset from pinned OTP"
    );
    eprintln!(
        "  gen-messaging-oracle capture OTP mailbox protocol messages as ETF; --verify checks drift"
    );
    eprintln!(
        "  gen-gc-oracle      regenerate gc_stress oracle from pinned OTP (full; gc_accounting curated)"
    );
    eprintln!(
        "  gen-lists-oracle   regenerate the lists:* oracle from pinned OTP (full; ho_only curated)"
    );
    eprintln!("  gen-maps-oracle    regenerate the maps:* oracle from pinned OTP (full)");
    eprintln!(
        "  gen-persistent-term-oracle  regenerate the persistent_term:* oracle's deterministic subset from pinned OTP"
    );
    eprintln!(
        "  gen-code-server-oracle      regenerate the driveable code: BIF subset of the code-server oracle from pinned OTP"
    );
    eprintln!(
        "  gen-ets-oracle     regenerate the ETS oracle's deterministic subset from pinned OTP"
    );
    eprintln!("  gen-crypto-oracle  regenerate the crypto:hash oracle from pinned OTP (full)");
    eprintln!("  gen-asn1-oracle    regenerate the dreamvm-bif-asn1 oracle from pinned OTP");
    eprintln!(
        "  gen-pg-oracle      spot-check the pg oracle against a live pg scope on pinned OTP"
    );
    eprintln!(
        "  gen-application-oracle  regenerate the application oracle's deterministic subset (verify in gen-all)"
    );
    eprintln!(
        "  gen-logger-oracle  spot-check the :logger level-dispatch oracle against pinned OTP"
    );
    eprintln!(
        "  gen-distribution-oracle  run the ETF round-trip suite (reproducible \
         distribution oracle; nonces are non-reproducible so no static wire oracle)"
    );
    eprintln!(
        "  gen-exception-oracle  regenerate the exception oracle from pinned OTP (full; \
         reason + class for all ten known exception scenarios, ADR 0008)"
    );
    eprintln!(
        "  gen-trace-oracle   capture trace scenarios under pinned OTP + verify the committed \
         trace oracle (observability O7); --write regenerates it"
    );
    eprintln!(
        "  check-trace-oracle OTP-free provenance check for the trace oracle (version pin + \
         fixture existence); wired into `just gate`"
    );
    eprintln!(
        "  gen-zlib-oracle    regenerate the zlib:* oracle's compression subset from pinned OTP"
    );
    eprintln!(
        "  gen-zstd-oracle    regenerate the zstd:* NIF oracle (frames, parameters, dict ids) \
         from pinned OTP"
    );
    eprintln!(
        "  gen-jiffy-oracle   regenerate jiffy oracle from the real jiffy NIF (git clone + cc; \
         skips gracefully if build env unavailable)"
    );
    eprintln!(
        "  gen-all-oracles    run every gen-X-oracle's read-only verify path (writes nothing) \
         and aggregate results"
    );
    eprintln!("  bif-gap-sweep      enumerate BIF MFAs DREAM doesn't yet implement vs OTP modules");
    eprintln!(
        "  check-bif-duplicates  detect duplicate (module, name, arity) BIF registrations \
         in the inventory and PROCESS_BIF_REGISTRY; fast-fail gate"
    );
    eprintln!(
        "  check-shim-callers    detect direct bif_*_shim calls outside registry declarations; \
         fast-fail gate (use bif_X_inner for cross-BIF chaining)"
    );
    eprintln!("  check-runtime-shims   validate ADR 0048 runtime shim markers and ledger rows");
    eprintln!(
        "  check-slice-5b-census verify the generated legacy-authority profile censuses; \
         --write regenerates them"
    );
    eprintln!(
        "  check-facade-aliases  assert the Rustler shim's `__private` exports every name \
         the `#[bif]`, `#[nif]`, `init!`, and `#[resource_impl]` expansions emit through it"
    );
    eprintln!(
        "  check-process-exit-callers reject scheduler removals that bypass owner revocation"
    );
    eprintln!(
        "  check-feature-skew    compile the skewed feature compositions a real consumer \
         requests and workspace unification hides"
    );
    eprintln!(
        "  check-test-deadlines  reject a test budget that its nextest cap can never let fire"
    );
    eprintln!(
        "  check-toolchain-resolution reject bare-name engine spawns that can resolve to DREAM"
    );
    eprintln!(
        "  check-build-locks     reject a committed dream.build.lock that no longer matches \
         the current dependency resolution"
    );
    eprintln!(
        "  upstream-corpus <refresh|path NAME> fetch upstream conformance suites by pinned commit"
    );
    eprintln!("  corpus <run|regen> SUITE  run an upstream suite and compare per-case verdicts");
    eprintln!(
        "  corpus reap [--check] [--all-slots | DIR...]  kill (or report) corpus processes \
         left running by an interrupted run"
    );
    eprintln!(
        "  corpus-status [CORPUS|--check]  regenerate the per-corpus status pages under \
         docs/reference/conformance/; with a corpus name, only that one"
    );
    eprintln!("  corpus-coverage [--check]  every corpus suite has a committed baseline");
    eprintln!("  check-corpus-classification  no recorded corpus divergence is still UNCLASSIFIED");
    eprintln!(
        "  corpus-regen-all [--jobs N] [--only PAT] [--rerecord]  baseline every suite that has \
         none, in parallel; --rerecord also re-records the ones that do"
    );
    eprintln!(
        "  corpus-run-all [--jobs N] [--only PAT]  verify every committed baseline, in parallel"
    );
    eprintln!(
        "  ecosystem <run|list|refresh> [pkg] [selector]  run an ecosystem package's own suite; \
         `list <pkg>` shows what a selector can name"
    );
    eprintln!("  check-ecosystem-anchors  ecosystem tags agree with the versions they track");
    eprintln!(
        "  check-compat-matrix   cross-check docs/reference/beam-compat-matrix.md against the BIF \
         inventory; reports missing/stale rows and status mismatches; fast-fail gate"
    );
    eprintln!(
        "  check-doc-links       every docs/**.md path named in tracked source must exist; \
         catches a doc move or deletion that left a code reference behind"
    );
    eprintln!(
        "  check-doc-style       enforce the double-hyphen rule on docs/ and the top-level \
         *.md files; CLI flags, code blocks, tables and links are exempt; fast-fail gate"
    );
    eprintln!(
        "  surface-inventory     render/verify docs/reference/rust-sdk/surface-inventory.md; \
         fails if a first-party verb or SDK module is untiered, or the page drifted \
         (--write to regenerate)"
    );
    eprintln!(
        "  prune-worktrees       remove stale .claude/worktrees/agent-* worktrees + \
         /tmp/dream-wt-* caches. Flags: --dry-run, --strategy merged|ttl|both, \
         --ttl-days N, --keep-current"
    );
    eprintln!("  verify-fixtures    verify .erl sha256 matches provenance (read-only; CI-safe)");
    eprintln!(
        "  verify-fixtures-deep [STEM ...]  recompile and byte-compare committed Erlang fixtures"
    );
    eprintln!(
        "  verify-otp-fixtures  verify committed otp/*.beam match the pinned OTP install (drift check)"
    );
    eprintln!(
        "  check-fixture-provenance  beam-centric provenance check: each .beam must have a \
         provenance entry and its .erl source hash must match; wired into `just gate`"
    );
    eprintln!(
        "  refresh-fixture-provenance  record new precompiled/recipe fixture hashes without \
         recompiling; refuses changed Erlang sources"
    );
    eprintln!(
        "  normalize-fixture-paths  rewrite Elixir .beam fixture Dbgi/Docs/CInf/Attr to carry \
         the relative source path; run after elixirc; idempotent"
    );
    eprintln!(
        "  install              produce the OTP-compatible DREAM install tree under \
         ~/.local/share/dream/<vsn>/ (see scripts/epmd_shim.sh; requires a prior \
         `cargo build --release -p dreamvm-cli`)"
    );
}

fn cmd_preflight() -> Result<(), String> {
    preflight::prepare_release_dependencies()?;
    preflight::check_release_prerequisites()?;

    // Everything from here down is COLLECTED rather than aborted on, so one
    // red stage does not hide the other forty-four. See `Sweep`.
    //
    // Two stages stay abort-first, and only two:
    //
    // * the prerequisite pair above. With a pinned toolchain missing, every
    //   downstream failure is a restatement of that one fact, and forty of
    //   them is noise rather than a diagnosis.
    // * `build`, immediately below. It is the sweep's one real data
    //   dependency: clippy, rustdoc, nextest, the doctests, the SDK consumers
    //   and every worked example all need a workspace that compiles, so
    //   continuing past a broken build produces ~40 cascading failures that
    //   say nothing the compiler error did not.
    //
    // `fmt` is not a dependency of anything, so it collects.
    //
    // Each stage is (label, cargo args, optional RUSTFLAGS). The RUSTFLAGS
    // slot lets a stage lint/build code that only compiles under a `--cfg`
    // the workspace default never sets; `None` uses the ambient environment.
    let stages: &[(&str, &[&str], Option<&str>)] = &[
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
            None,
        ),
        // Immediately after the unified clippy, for the reason the stage
        // exists: `--workspace` UNIFIES features, so a crate and its dependency
        // always agree about a same-named feature and the skew that one shipped
        // consumer requests cannot arise in any stage above. Cheap here because
        // `build` and `clippy` already compiled everything else.
        ("feature skew", &["xtask", "check-feature-skew"], None),
        // Bin targets get their own pass, before the lib pass. Documenting both
        // in one invocation trips cargo issue 6313: `dreamvm-cli`'s `dreamvm`
        // bin renders to the same doc path as the `dreamvm` facade lib, and
        // cargo warns about the collision. Separate passes silence that, and
        // running the lib pass last leaves the facade crate's page on disk for
        // anyone who browses the rendered output. `--lib` alone left every bin
        // target: `xtask` included: unlinted.
        (
            "strict rustdoc (bins)",
            &[
                "--config",
                "build.rustdocflags=[\"-D\",\"warnings\"]",
                "doc",
                "--workspace",
                "--bins",
                "--no-deps",
            ],
            None,
        ),
        (
            "strict rustdoc",
            &[
                "--config",
                "build.rustdocflags=[\"-D\",\"warnings\"]",
                "doc",
                "--workspace",
                "--lib",
                "--no-deps",
            ],
            None,
        ),
        // Optional Rustler compatibility modules are not enabled by the
        // workspace's default feature graph. Keep the complete Serde surface
        // permanently linted and documented under the feature that exposes it.
        (
            "Rustler serde clippy",
            &[
                "clippy",
                "-p",
                "rustler",
                "--features",
                "serde",
                "--all-targets",
                "--",
                "-D",
                "warnings",
            ],
            None,
        ),
        (
            "Rustler serde strict rustdoc",
            &[
                "--config",
                "build.rustdocflags=[\"-D\",\"warnings\"]",
                "doc",
                "-p",
                "rustler",
                "--features",
                "serde",
                "--lib",
                "--no-deps",
            ],
            None,
        ),
        // Run the facade UI suite in two isolated Cargo resolutions. The
        // default-only invocation proves SerdeTerm is absent without the
        // optional feature; the feature-on invocation covers the complete
        // module plus its alias-hidden dirty-boundary diagnostic.
        (
            "Rustler default-feature UI",
            &["test", "-p", "rustler", "--test", "nif_ui"],
            None,
        ),
        (
            "Rustler serde tests",
            &["test", "-p", "rustler", "--features", "serde"],
            None,
        ),
        // The dreamvm-acceptance cluster/channels/liveview harnesses sit behind
        // `#![cfg(acceptance)]`, so the `--workspace --all-targets` clippy above
        // never compiles them: a clippy error inside an acceptance test is
        // latent until someone runs `just acceptance`. Lint the acceptance
        // crate's tests under the cfg so those errors surface in CI, not on a
        // release day. Scoped to `-p dreamvm-acceptance --tests` to stay cheap
        // (one crate under one extra cfg, not the whole workspace twice).
        (
            "acceptance-cfg clippy",
            &[
                "clippy",
                "-p",
                "dreamvm-acceptance",
                "--tests",
                "--",
                "-D",
                "warnings",
            ],
            Some("--cfg acceptance"),
        ),
        // Tests run under `cargo nextest` instead of `cargo test`. cargo test
        // runs the workspace's ~649 test binaries one at a time, holding the
        // machine to ~1 core while the rest sit idle (measured baseline:
        // ~116% CPU = 1.16 of 32 cores, never finishes inside the 20-min
        // preflight cap). nextest runs binaries in parallel across cores
        // (~16.7 of 32 averaged, ~31 of 32 at peak) and bounds hangs via the
        // slow-timeout in .config/nextest.toml (180s hard cap) so a stuck
        // test is reported as a bounded failure instead of hanging preflight
        // forever. nextest reuses cargo's test build artifacts, so this stage
        // inherits the warm `cargo build --workspace` above.
        //
        // Two stages: nextest 0.9.138 in this build does not expose a
        // `--doctests` / `--doc` flag (that support is gated behind the
        // `nextest-experimental` cargo feature, which is not enabled in the
        // shipped binary; `cargo nextest run --doctests` errors with
        // "unexpected argument"). nextest handles unit + integration tests;
        // doctests stay on `cargo test --doc` so coverage is preserved.
        // Doctests are few and not the throughput sink, so the split has no
        // perf cost worth chasing.
        // `--no-fail-fast` because the default cancels the run on the first
        // failure. A preflight sweep is a diagnosis, not a tripwire: stopping
        // early left 181 of 13371 tests unrun and hid whether the failure was
        // one flaky differential or a whole subsystem. Running to completion
        // costs the remaining wall time once and answers that in the same
        // report.
        (
            "test (nextest)",
            &["nextest", "run", "--workspace", "--no-fail-fast"],
            None,
        ),
        // The workspace enables `dreamvm-process/unsafe-arena` through the
        // top-level VM. Cargo feature unification therefore cannot prove that
        // the process crate's own documented default test command works. Keep
        // one isolated invocation so representation-sensitive assertions and
        // cfg branches cannot hide behind the workspace feature set.
        (
            "dreamvm-process standalone default tests",
            &["test", "-p", "dreamvm-process", "--lib"],
            None,
        ),
        ("doctest", &["test", "--workspace", "--doc"], None),
        (
            "default, native-only, and feature-unified Rust consumers",
            &["xtask", "check-sdk-consumer"],
            None,
        ),
        // Criterion's test mode runs one smoke iteration for every native
        // boundary row. This verifies codec shape, service startup, concurrent
        // calls, and clean shutdown without treating debug timings as data.
        (
            "native boundary benchmark smoke",
            &["test", "--benches", "-p", "dreamvm-native"],
            None,
        ),
        (
            "native SDK lints",
            &[
                "run",
                "--quiet",
                "-p",
                "dreamvm-cli",
                "--",
                "lint",
                "--deny-lints",
                "examples/embedded-rules/src",
                "examples/embedded-rules/tests",
                "examples/embedded-elixir/src",
                "examples/embedded-elixir/tests",
                "examples/calling-beam/src",
                "examples/calling-beam/tests",
                "examples/interop-testing/src",
                "examples/interop-testing/tests",
                "examples/native-counter/src",
                "examples/native-supervision/src",
                "examples/process-homes/src",
                "examples/erlang-interop/native/counter/src",
                "examples/gleam-interop/native/counter/src",
                "examples/native-extension/native/extension/src",
                "examples/ported-nif/native/dream/src",
                "examples/supervised-counter/native/counter/src",
                "examples/tokenboard/native/liveview/src",
                "examples/tokenboard/native/services/src",
                "examples/tokenboard/native/services/tests",
                "examples/tokio-host/src",
                "tests/external-consumers/native-sdk/src",
            ],
            None,
        ),
        (
            "supervised counter example",
            &["xtask", "check-supervised-counter"],
            None,
        ),
        (
            "Erlang interop example",
            &["xtask", "check-erlang-interop"],
            None,
        ),
        (
            "native extension example",
            &["xtask", "check-native-extension"],
            None,
        ),
        (
            "ported NIF differential",
            &["xtask", "check-ported-nif"],
            None,
        ),
        (
            "Gleam interop example",
            &["xtask", "check-gleam-interop"],
            None,
        ),
        // The dreamvm-jit-cranelift execution path (execute_jit, shims) and
        // its interp-vs-JIT equivalence tests sit behind the `unsafe-jit`
        // feature, which is off by default (ADR 0009). The workspace stages
        // above never compile them, so the JIT can rot silently. Build,
        // lint, and test the crate with the feature on so CI exercises it.
        (
            "jit unsafe-jit clippy",
            &[
                "clippy",
                "-p",
                "dreamvm-jit-cranelift",
                "--features",
                "unsafe-jit",
                "--all-targets",
                "--",
                "-D",
                "warnings",
            ],
            None,
        ),
        (
            "jit unsafe-jit test",
            &[
                "test",
                "-p",
                "dreamvm-jit-cranelift",
                "--features",
                "unsafe-jit",
            ],
            None,
        ),
        // The deep-recursion native-stack-overflow regression
        // (`dreamvm/tests/sieve_stack_overflow.rs`, the `JIT_STACK_RED_ZONE`
        // guard). It reproduces ONLY in an optimised build: a debug build
        // deopt-re-runs `sieve/1` in the interpreter instead of bouncing
        // interp<->JIT natively, so the overflow never happens. Hence a dedicated
        // RELEASE stage (scoped to the one test target to bound the extra
        // release-build cost); the feature-gated test compiles out of the
        // debug workspace stages above.
        (
            "sieve stack-overflow regression (release, unsafe-jit)",
            &[
                "test",
                "-p",
                "dreamvm",
                "--release",
                "--features",
                "unsafe-jit",
                "--test",
                "sieve_stack_overflow",
            ],
            None,
        ),
    ];

    // The integrity tier: cross-cutting repo invariants. Cheap (seconds for
    // the whole set) and it runs FIRST, because it used to run last -- which
    // made a broken doc link or a stale version stamp a 36-minute discovery
    // instead of a 4-second one.
    //
    // `check-corpus-classification` is deliberately absent: it is expected-red
    // until the recorded divergence backlog is classified, so it lives in the
    // `integrity` justfile tier with `corpus-coverage --check` rather than in
    // `integrity-core`, which is what `gate` treats as mandatory. Run
    // `just check-corpus-classification` to see the current count.
    let integrity: &[(&str, &[&str], Option<&str>)] = &[
        (
            "corpus-status",
            &["xtask", "corpus-status", "--check"],
            None,
        ),
        (
            "check-ecosystem-anchors",
            &["xtask", "check-ecosystem-anchors"],
            None,
        ),
        // The full integrity-gate set that `just gate` runs (justfile gate
        // recipe). preflight is documented as the full local CI sweep and
        // prints "all required gates green", so it must run every gate `just
        // gate` treats as mandatory: not just check-layers. Otherwise a
        // green preflight could mask a failing BIF-duplicate, shim-caller,
        // compat-matrix, or fixture-provenance check.
        ("xtask check-layers", &["xtask", "check-layers"], None),
        (
            "xtask check-version-stamps",
            &["xtask", "check-version-stamps"],
            None,
        ),
        (
            "xtask check-bif-duplicates",
            &["xtask", "check-bif-duplicates"],
            None,
        ),
        (
            "xtask check-shim-callers",
            &["xtask", "check-shim-callers"],
            None,
        ),
        (
            "xtask check-runtime-shims",
            &["xtask", "check-runtime-shims"],
            None,
        ),
        (
            "xtask check-slice-5b-census",
            &["xtask", "check-slice-5b-census"],
            None,
        ),
        (
            "xtask check-facade-aliases",
            &["xtask", "check-facade-aliases"],
            None,
        ),
        (
            "xtask check-process-exit-callers",
            &["xtask", "check-process-exit-callers"],
            None,
        ),
        (
            "xtask check-test-deadlines",
            &["xtask", "check-test-deadlines"],
            None,
        ),
        (
            "xtask check-toolchain-resolution",
            &["xtask", "check-toolchain-resolution"],
            None,
        ),
        (
            "xtask check-build-locks",
            &["xtask", "check-build-locks"],
            None,
        ),
        (
            "xtask check-compat-matrix",
            &["xtask", "check-compat-matrix"],
            None,
        ),
        ("xtask check-doc-links", &["xtask", "check-doc-links"], None),
        ("xtask check-doc-style", &["xtask", "check-doc-style"], None),
        (
            "xtask surface-inventory",
            &["xtask", "surface-inventory"],
            None,
        ),
        (
            "xtask check-fixture-provenance",
            &["xtask", "check-fixture-provenance"],
            None,
        ),
        (
            "xtask check-trace-oracle",
            &["xtask", "check-trace-oracle"],
            None,
        ),
        // LAST: expected to fail until every corpus suite has a baseline, and
        // it must not mask the checks above it.
        (
            "corpus-coverage",
            &["xtask", "corpus-coverage", "--check"],
            None,
        ),
    ];

    let total_start = Instant::now();
    let mut sweep = Sweep::default();

    // Integrity first. These are seconds for the whole set and they answer a
    // question that does not depend on anything below: are the repo's
    // cross-cutting invariants intact? Running them last -- as this did --
    // meant a broken doc link surfaced after the 36-minute build and test
    // sweep rather than before it.
    let integrity_start = Instant::now();
    let integrity_mark = sweep.mark();
    for (label, args, rustflags) in integrity {
        sweep.stage(label, args, *rustflags);
    }
    sweep.report_tier(
        "integrity",
        "are the repo invariants intact?",
        integrity_start,
        integrity_mark,
    );

    let harness_start = Instant::now();
    let harness_mark = sweep.mark();
    sweep.external(
        "process-density harness tests",
        "python3",
        &[
            "-B",
            "-m",
            "unittest",
            "scripts/test_perf_process_density.py",
        ],
    );
    sweep.report_tier(
        "harness",
        "does the measurement harness itself still work?",
        harness_start,
        harness_mark,
    );

    let build_start = Instant::now();
    let build_mark = sweep.mark();
    sweep.stage("fmt", &["fmt", "--check", "--all"], None);
    // The one abort. A workspace that does not compile makes every stage below
    // fail for the same reason, and forty restatements of one compiler error
    // is strictly less information than the error. What has already been
    // collected is reported first, so nothing found above is lost.
    if let Err(error) = run_preflight_stage("build", &["build", "--workspace"], None) {
        return Err(sweep.abort(&error));
    }
    for (label, args, rustflags) in stages {
        sweep.stage(label, args, *rustflags);
    }
    // The term-kernel migration composition, for the same reason the two
    // `unsafe-jit` stages above exist: `term-heap-kernel-migration` is
    // default-off, so every stage before this one compiles the workspace
    // WITHOUT it and the `#[cfg(feature = "term-heap-kernel-migration")]` code
    // in dreamvm-term, -gc, -process, -interp, -sched and -jit-cranelift can
    // rot unnoticed. It already had: a source guard in dreamvm-term went red
    // and stayed red, because nothing on the required path ran it.
    //
    // A plain `--features term-heap-kernel-migration` on the workspace or on
    // dreamvm-cli cannot express it -- the feature refuses to coexist with the
    // default `unsafe-arena` heap authority or with generated-native entry's
    // owning-`Term` ABI, and dreamvm-cli enables both by default. The script
    // owns the `--no-default-features` plumbing that combination needs, plus
    // the feature-tree assertions and the two compositions that must FAIL to
    // compile, which no cargo invocation can assert on its own.
    //
    // Not in `just gate`: cold, the composition is its own feature unification
    // and costs about 2m45s, against a gate measured in seconds. Warm it is
    // ~11s, which is what it costs here, preflight having built none of it.
    sweep.external(
        "term-heap kernel migration matrix",
        "bash",
        &["scripts/check-term-heap-kernel-matrix.sh"],
    );
    sweep.report_tier(
        "build, test, and assembly",
        "does it compile, pass, and assemble?",
        build_start,
        build_mark,
    );

    #[cfg(unix)]
    let unix_start = Instant::now();
    #[cfg(unix)]
    let unix_mark = sweep.mark();

    #[cfg(unix)]
    sweep.stage(
        "pinned launcher compatibility differential",
        &[
            "test",
            "-p",
            "dreamvm-cli",
            "--test",
            "integration",
            "compatibility_",
            "--",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ],
        None,
    );

    #[cfg(unix)]
    sweep.stage(
        "interactive IEx Ctrl+C compatibility differential",
        &[
            "test",
            "-p",
            "dreamvm-cli",
            "--test",
            "dream_iex_ctrlc_break_diff",
            "iex_ctrlc_raises_break_menu_and_a_halts",
            "--",
            "--ignored",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ],
        None,
    );

    #[cfg(unix)]
    sweep.report_tier(
        "Unix-only differentials",
        "do the PTY and launcher paths match OTP?",
        unix_start,
        unix_mark,
    );

    #[cfg(not(unix))]
    eprintln!(
        "preflight: pinned launcher and interactive IEx differentials not applicable on {}; \
         Unix-only coverage excluded",
        std::env::consts::OS
    );

    sweep.finish(total_start)
}

/// Where a sweep stood when a tier opened, so the tier can report its own
/// share of the run rather than the whole.
#[derive(Clone, Copy)]
struct TierMark {
    run: usize,
    failed: usize,
}

/// Run every preflight stage, remember which failed, and report at the end.
///
/// `?` on each stage made the longest sweep in the project stop at its first
/// red -- on exactly the run where a complete failure list is worth the most,
/// because the next attempt costs another forty minutes to reach the same
/// point. Preflight is a diagnosis, not a tripwire, and this is the same
/// collect-and-continue shape `scripts/sweep.sh` gives `just gate`, so the two
/// read alike.
#[derive(Default)]
struct Sweep {
    run: usize,
    failures: Vec<(String, String)>,
}

impl Sweep {
    /// Where the sweep stands now, for the next [`Self::report_tier`].
    fn mark(&self) -> TierMark {
        TierMark {
            run: self.run,
            failed: self.failures.len(),
        }
    }

    /// Run one `cargo` stage, recording a failure rather than propagating it.
    fn stage(&mut self, label: &str, args: &[&str], rustflags: Option<&str>) {
        let outcome = run_preflight_stage(label, args, rustflags);
        self.record(label, outcome);
    }

    /// Run one non-cargo stage, recording a failure rather than propagating it.
    fn external(&mut self, label: &str, program: &str, args: &[&str]) {
        let outcome = run_external_preflight_stage(label, program, args);
        self.record(label, outcome);
    }

    fn record(&mut self, label: &str, outcome: Result<(), String>) {
        self.run += 1;
        if let Err(error) = outcome {
            // Announced here as well as in the summary: in a sweep this long
            // the streamed position is what ties a failure to the output above
            // it, and the summary is read after everything has scrolled past.
            eprintln!("preflight: !!!! {label} FAILED -- {error}");
            self.failures.push((label.to_owned(), error));
        }
    }

    /// Close one tier with its question, its failure count, and elapsed time.
    ///
    /// Naming the question each tier answers is not decoration: the sweep was
    /// a flat list of stages, so "what did this prove?" had no answer short of
    /// reading the whole thing. The COUNT is what a collecting sweep adds --
    /// with no `?` to stop it, a tier's line is otherwise indistinguishable
    /// whether nothing failed or all of it did. The elapsed line is what makes
    /// a budget enforceable later.
    fn report_tier(&self, name: &str, question: &str, start: Instant, mark: TierMark) {
        let run = self.run - mark.run;
        let failed = self.failures.len() - mark.failed;
        let verdict = if failed == 0 {
            format!("{run} stage(s) ok")
        } else {
            format!("{failed} of {run} stage(s) FAILED")
        };
        eprintln!(
            "preflight: [{name}] {question} -- {verdict}, {:.1}s",
            start.elapsed().as_secs_f32()
        );
    }

    /// Stop the sweep on a stage nothing below it can survive.
    ///
    /// Everything already collected is named first: an abort is a reason to
    /// stop running, not a reason to throw away what the run has found.
    fn abort(self, reason: &str) -> String {
        let mut message = String::new();
        if !self.failures.is_empty() {
            message.push_str(&format!(
                "{} stage(s) had already failed before this:\n{}\n",
                self.failures.len(),
                self.listed()
            ));
        }
        message.push_str(&format!(
            "{reason}\nEverything below this stage needs a workspace that compiles, so the sweep              stopped here rather than reporting the same error forty more times."
        ));
        message
    }

    /// Report the whole sweep. `Err` whenever anything failed.
    fn finish(self, start: Instant) -> Result<(), String> {
        let elapsed = start.elapsed().as_secs_f32();
        if self.failures.is_empty() {
            eprintln!(
                "preflight: all {} required gates green ({elapsed:.1}s total)",
                self.run
            );
            return Ok(());
        }
        Err(format!(
            "preflight: {} of {} stages FAILED ({elapsed:.1}s total)\n{}",
            self.failures.len(),
            self.run,
            self.listed()
        ))
    }

    /// The failures, one indented line each, in the order they happened.
    ///
    /// Labels only: each stage's own output is already streamed above, and a
    /// summary that repeats it is only an improvement while it stays readable.
    fn listed(&self) -> String {
        self.failures
            .iter()
            .map(|(label, error)| {
                let first_line = error.lines().next().unwrap_or(error);
                format!("  {label}: {first_line}")
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn run_preflight_stage(label: &str, args: &[&str], rustflags: Option<&str>) -> Result<(), String> {
    let stage_start = Instant::now();
    eprintln!("preflight: {label} ...");
    let mut cmd = Command::new("cargo");
    cmd.args(args);
    if let Some(flags) = rustflags {
        cmd.env("RUSTFLAGS", flags);
    }
    let status = cmd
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
    Ok(())
}

fn run_external_preflight_stage(label: &str, program: &str, args: &[&str]) -> Result<(), String> {
    let stage_start = Instant::now();
    eprintln!("preflight: {label} ...");
    let status = Command::new(program)
        .args(args)
        .status()
        .map_err(|e| format!("failed to spawn {program} for stage `{label}`: {e}"))?;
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
    Ok(())
}

fn cmd_check_sdk_consumer() -> Result<(), String> {
    let root = MetadataCommand::new()
        .no_deps()
        .exec()
        .map_err(|error| format!("could not read workspace metadata: {error}"))?;
    let manifest = root
        .workspace_root
        .join("tests/external-consumers/Cargo.toml");

    let declined_allocator_manifest = root
        .workspace_root
        .join("tests/external-consumers/rustler-allocator-declined/Cargo.toml");
    match MetadataCommand::new()
        .manifest_path(&declined_allocator_manifest)
        .exec()
    {
        Ok(_) => {
            return Err(
                "Rustler's permanently declined allocator feature unexpectedly resolved".to_owned(),
            );
        }
        Err(error) => {
            let message = error.to_string();
            if !message.contains("feature `allocator`")
                || !message.contains("does not have that feature")
            {
                return Err(format!(
                    "Rustler allocator rejection did not identify the declined feature: {error}"
                ));
            }
        }
    }

    let fixture = MetadataCommand::new()
        .manifest_path(&manifest)
        .no_deps()
        .exec()
        .map_err(|error| format!("could not read external consumer metadata: {error}"))?;
    let native = fixture
        .packages
        .iter()
        .find(|package| package.name.as_str() == "native-sdk-consumer")
        .ok_or_else(|| "external consumers must include native-sdk-consumer".to_owned())?;
    let nif = fixture
        .packages
        .iter()
        .find(|package| package.name.as_str() == "nif-component-consumer")
        .ok_or_else(|| "external consumers must include nif-component-consumer".to_owned())?;
    let dependency_kinds = fixture
        .packages
        .iter()
        .find(|package| package.name.as_str() == "facade-dependency-kinds")
        .ok_or_else(|| "external consumers must include facade-dependency-kinds".to_owned())?;
    let native_capability = fixture
        .packages
        .iter()
        .find(|package| package.name.as_str() == "native-capability-requester")
        .ok_or_else(|| "external consumers must include native-capability-requester".to_owned())?;
    let beam_capability = fixture
        .packages
        .iter()
        .find(|package| package.name.as_str() == "beam-capability-requester")
        .ok_or_else(|| "external consumers must include beam-capability-requester".to_owned())?;
    let test_facade = fixture
        .packages
        .iter()
        .find(|package| package.name.as_str() == "test-facade-consumer")
        .ok_or_else(|| "external consumers must include test-facade-consumer".to_owned())?;
    let rustler_default = fixture
        .packages
        .iter()
        .find(|package| package.name.as_str() == "rustler-feature-default")
        .ok_or_else(|| "external consumers must include rustler-feature-default".to_owned())?;
    let rustler_requester = fixture
        .packages
        .iter()
        .find(|package| package.name.as_str() == "rustler-feature-requester")
        .ok_or_else(|| "external consumers must include rustler-feature-requester".to_owned())?;

    let dependencies = |package: &cargo_metadata::Package| {
        package
            .dependencies
            .iter()
            .map(|dependency| (dependency.name.to_string(), dependency.kind))
            .collect::<HashSet<_>>()
    };
    let native_dependencies = dependencies(native);
    let expected_native = HashSet::from([
        ("dreamvm-native".to_owned(), DependencyKind::Normal),
        ("dreamvm-test".to_owned(), DependencyKind::Development),
    ]);
    if native_dependencies != expected_native {
        return Err(format!(
            "native SDK consumer dependencies must be exactly dreamvm-native plus the dreamvm-test dev dependency; found {native_dependencies:?}"
        ));
    }
    if native
        .dependencies
        .iter()
        .find(|dependency| dependency.name == "dreamvm-native")
        .and_then(|dependency| dependency.rename.as_deref())
        != Some("sdk")
    {
        return Err("native SDK fixture must exercise a renamed facade dependency".to_owned());
    }
    let nif_dependencies = dependencies(nif);
    let expected_nif = HashSet::from([("dreamvm-nif".to_owned(), DependencyKind::Normal)]);
    if nif_dependencies != expected_nif {
        return Err(format!(
            "NIF component consumer must depend only on dreamvm-nif; found {nif_dependencies:?}"
        ));
    }
    if nif
        .dependencies
        .iter()
        .find(|dependency| dependency.name == "dreamvm-nif")
        .and_then(|dependency| dependency.rename.as_deref())
        != Some("codec")
    {
        return Err("NIF fixture must exercise a renamed component dependency".to_owned());
    }

    let kind_dependencies = dependencies(dependency_kinds);
    let expected_kinds = HashSet::from([
        ("dreamvm-native".to_owned(), DependencyKind::Normal),
        ("dreamvm-nif".to_owned(), DependencyKind::Development),
    ]);
    if kind_dependencies != expected_kinds {
        return Err(format!(
            "dependency-kind fixture must pair the normal facade with a dev-only component; found {kind_dependencies:?}"
        ));
    }

    let capability_dependencies = dependencies(native_capability);
    let expected_capability =
        HashSet::from([("dreamvm-native".to_owned(), DependencyKind::Normal)]);
    if capability_dependencies != expected_capability {
        return Err(format!(
            "native capability fixture must depend only on dreamvm-native; found {capability_dependencies:?}"
        ));
    }
    let native_sdk = native_capability
        .dependencies
        .iter()
        .find(|dependency| dependency.name == "dreamvm-native")
        .ok_or_else(|| "native capability fixture must depend on dreamvm-native".to_owned())?;
    if native_sdk.rename.as_deref() != Some("sdk")
        || native_sdk.uses_default_features
        || native_sdk.features != ["native-processes"]
    {
        return Err(format!(
            "native capability fixture must rename the facade and request only native-processes; rename={:?}, default_features={}, features={:?}",
            native_sdk.rename, native_sdk.uses_default_features, native_sdk.features
        ));
    }

    let beam_dependencies = dependencies(beam_capability);
    if beam_dependencies != expected_capability {
        return Err(format!(
            "BEAM capability fixture must depend only on dreamvm-native; found {beam_dependencies:?}"
        ));
    }
    let beam_sdk = beam_capability
        .dependencies
        .iter()
        .find(|dependency| dependency.name == "dreamvm-native")
        .ok_or_else(|| "BEAM capability fixture must depend on dreamvm-native".to_owned())?;
    if beam_sdk.uses_default_features || beam_sdk.features != ["beam"] {
        return Err(format!(
            "BEAM capability fixture must request only the additive beam feature; default_features={}, features={:?}",
            beam_sdk.uses_default_features, beam_sdk.features
        ));
    }

    let test_facade_dependencies = dependencies(test_facade);
    let expected_test_facade = HashSet::from([("dreamvm-test".to_owned(), DependencyKind::Normal)]);
    if test_facade_dependencies != expected_test_facade {
        return Err(format!(
            "test facade consumer must depend only on dreamvm-test; found {test_facade_dependencies:?}"
        ));
    }

    let rustler_only = HashSet::from([("rustler".to_owned(), DependencyKind::Normal)]);
    for (label, package) in [
        ("Rustler default-feature fixture", rustler_default),
        ("Rustler explicit-feature fixture", rustler_requester),
    ] {
        let found = dependencies(package);
        if found != rustler_only {
            return Err(format!(
                "{label} must depend only on rustler; found {found:?}"
            ));
        }
    }

    let rustler_default_dependency = rustler_default
        .dependencies
        .iter()
        .find(|dependency| dependency.name == "rustler")
        .ok_or_else(|| "Rustler default-feature fixture must depend on rustler".to_owned())?;
    if !rustler_default_dependency.uses_default_features
        || !rustler_default_dependency.features.is_empty()
    {
        return Err(format!(
            "Rustler default-feature fixture must request only defaults; default_features={}, features={:?}",
            rustler_default_dependency.uses_default_features, rustler_default_dependency.features
        ));
    }

    let rustler_explicit_dependency = rustler_requester
        .dependencies
        .iter()
        .find(|dependency| dependency.name == "rustler")
        .ok_or_else(|| "Rustler explicit-feature fixture must depend on rustler".to_owned())?;
    let requested_rustler_features = rustler_explicit_dependency
        .features
        .iter()
        .map(ToString::to_string)
        .collect::<HashSet<_>>();
    let expected_rustler_request = HashSet::from([
        "big_integer".to_owned(),
        "derive".to_owned(),
        "nif_version_2_17".to_owned(),
        "serde".to_owned(),
    ]);
    if rustler_explicit_dependency.uses_default_features
        || requested_rustler_features != expected_rustler_request
    {
        return Err(format!(
            "Rustler explicit-feature fixture must disable defaults and request the safe 0.37.4 feature set; default_features={}, features={:?}",
            rustler_explicit_dependency.uses_default_features, rustler_explicit_dependency.features
        ));
    }

    let feature_graph = MetadataCommand::new()
        .manifest_path(&manifest)
        .exec()
        .map_err(|error| format!("could not resolve external consumer feature graph: {error}"))?;
    let rustler_package = feature_graph
        .packages
        .iter()
        .find(|package| package.name.as_str() == "rustler")
        .ok_or_else(|| "external consumer graph must include the Rustler shim".to_owned())?;
    if rustler_package.version.to_string() != "0.37.4" {
        return Err(format!(
            "external consumer graph must resolve the Rustler 0.37.4 shim; found {}",
            rustler_package.version
        ));
    }
    let declared_rustler_features = rustler_package
        .features
        .iter()
        .map(|(feature, edges)| {
            (
                feature.to_string(),
                edges
                    .iter()
                    .map(ToString::to_string)
                    .collect::<HashSet<_>>(),
            )
        })
        .collect::<HashMap<_, _>>();
    let expected_declared_rustler_features = HashMap::from([
        (
            "big_integer".to_owned(),
            HashSet::from(["dep:num-bigint".to_owned()]),
        ),
        (
            "default".to_owned(),
            HashSet::from(["nif_version_2_15".to_owned()]),
        ),
        ("derive".to_owned(), HashSet::new()),
        ("nif_version_2_14".to_owned(), HashSet::new()),
        (
            "nif_version_2_15".to_owned(),
            HashSet::from(["nif_version_2_14".to_owned()]),
        ),
        (
            "nif_version_2_16".to_owned(),
            HashSet::from(["nif_version_2_15".to_owned()]),
        ),
        (
            "nif_version_2_17".to_owned(),
            HashSet::from(["nif_version_2_16".to_owned()]),
        ),
        ("serde".to_owned(), HashSet::from(["dep:serde".to_owned()])),
        (
            "term-heap-kernel-migration".to_owned(),
            HashSet::from([
                "dreamvm-bif-erlang/term-heap-kernel-migration".to_owned(),
                "dreamvm-bif-traits/term-heap-kernel-migration".to_owned(),
                "dreamvm-code-server/term-heap-kernel-migration".to_owned(),
                "dreamvm-error/term-heap-kernel-migration".to_owned(),
                "dreamvm-etf/term-heap-kernel-migration".to_owned(),
                "dreamvm-nif/term-heap-kernel-migration".to_owned(),
                "dep:dreamvm-process".to_owned(),
                "dreamvm-process/term-heap-kernel-migration".to_owned(),
                "dreamvm-resources/term-heap-kernel-migration".to_owned(),
                "dreamvm-term/term-heap-kernel-migration".to_owned(),
            ]),
        ),
    ]);
    if declared_rustler_features != expected_declared_rustler_features {
        return Err(format!(
            "Rustler 0.37.4 must declare exactly the safe feature graph: found {declared_rustler_features:?}, expected {expected_declared_rustler_features:?}"
        ));
    }
    let optional_rustler_dependencies = rustler_package
        .dependencies
        .iter()
        .filter(|dependency| dependency.kind == DependencyKind::Normal && dependency.optional)
        .map(|dependency| (dependency.name.to_string(), dependency.req.to_string()))
        .collect::<HashSet<_>>();
    let expected_optional_rustler_dependencies = HashSet::from([
        ("dreamvm-process".to_owned(), "*".to_owned()),
        ("num-bigint".to_owned(), "^0.4".to_owned()),
        ("serde".to_owned(), "^1".to_owned()),
    ]);
    if optional_rustler_dependencies != expected_optional_rustler_dependencies {
        return Err(format!(
            "Rustler 0.37.4 must declare exactly its safe optional dependencies and the internal selected-process edge: found {optional_rustler_dependencies:?}, expected {expected_optional_rustler_dependencies:?}"
        ));
    }
    let rustler_node = feature_graph
        .resolve
        .as_ref()
        .into_iter()
        .flat_map(|resolve| &resolve.nodes)
        .find(|node| node.id == rustler_package.id)
        .ok_or_else(|| "external consumer graph must resolve a Rustler feature node".to_owned())?;
    let unified_rustler_features = rustler_node
        .features
        .iter()
        .map(ToString::to_string)
        .collect::<HashSet<_>>();
    let expected_unified_rustler_features = HashSet::from([
        "big_integer".to_owned(),
        "default".to_owned(),
        "derive".to_owned(),
        "nif_version_2_14".to_owned(),
        "nif_version_2_15".to_owned(),
        "nif_version_2_16".to_owned(),
        "nif_version_2_17".to_owned(),
        "serde".to_owned(),
    ]);
    if unified_rustler_features != expected_unified_rustler_features {
        return Err(format!(
            "Rustler 0.37.4 features did not unify through the exact safe chain: found {unified_rustler_features:?}, expected {expected_unified_rustler_features:?}"
        ));
    }

    let native_only = HashSet::from([("dreamvm-native".to_owned(), DependencyKind::Normal)]);
    let embedded_rules = HashSet::from([
        ("dreamvm-native".to_owned(), DependencyKind::Normal),
        ("dreamvm-build".to_owned(), DependencyKind::Build),
    ]);
    let native_with_tokio = HashSet::from([
        ("dreamvm-native".to_owned(), DependencyKind::Normal),
        ("tokio".to_owned(), DependencyKind::Normal),
    ]);
    let interop_test = HashSet::from([
        ("dreamvm-native".to_owned(), DependencyKind::Normal),
        ("dreamvm-test".to_owned(), DependencyKind::Development),
    ]);
    let examples = [
        (
            "native-counter",
            "dreamvm-native-counter-example",
            native_only.clone(),
        ),
        (
            "native-supervision",
            "dreamvm-native-supervision-example",
            native_only.clone(),
        ),
        (
            "embedded-rules",
            "dreamvm-embedded-rules-example",
            embedded_rules,
        ),
        (
            "embedded-elixir",
            "dreamvm-embedded-elixir-example",
            native_with_tokio.clone(),
        ),
        (
            "calling-beam",
            "dreamvm-calling-beam-example",
            native_only.clone(),
        ),
        (
            "process-homes",
            "dreamvm-process-homes-example",
            native_only.clone(),
        ),
        (
            "tokio-host",
            "dreamvm-tokio-host-example",
            native_with_tokio,
        ),
        (
            "interop-testing",
            "dreamvm-interop-testing-example",
            interop_test,
        ),
    ];

    for (name, package_name, expected_dependencies) in &examples {
        let example_manifest = root
            .workspace_root
            .join(format!("examples/{name}/Cargo.toml"));
        let example = MetadataCommand::new()
            .manifest_path(&example_manifest)
            .no_deps()
            .exec()
            .map_err(|error| format!("could not read {name} metadata: {error}"))?;
        let example_package = example
            .packages
            .iter()
            .find(|package| package.name.as_str() == *package_name)
            .ok_or_else(|| format!("examples must include {package_name}"))?;
        let example_dependencies = dependencies(example_package);
        if &example_dependencies != expected_dependencies {
            return Err(format!(
                "{name} has unexpected dependencies: found {example_dependencies:?}, expected {expected_dependencies:?}"
            ));
        }

        if matches!(
            *name,
            "native-counter" | "native-supervision" | "process-homes" | "tokio-host"
        ) {
            let sdk = example_package
                .dependencies
                .iter()
                .find(|dependency| dependency.name == "dreamvm-native")
                .ok_or_else(|| format!("{name} must depend on dreamvm-native"))?;
            if sdk.uses_default_features || sdk.features != ["native-processes"] {
                return Err(format!(
                    "{name} must request only the explicit native-processes capability; default_features={}, features={:?}",
                    sdk.uses_default_features, sdk.features
                ));
            }
        }

        let graph = MetadataCommand::new()
            .manifest_path(&example_manifest)
            .exec()
            .map_err(|error| format!("could not resolve {name} graph: {error}"))?;
        if graph
            .packages
            .iter()
            .any(|package| package.name.as_str() == "dreamvm-cli")
        {
            return Err(format!("{name} must not pull in dreamvm-cli"));
        }
        let archive_features = graph
            .resolve
            .as_ref()
            .into_iter()
            .flat_map(|resolve| &resolve.nodes)
            .flat_map(|node| &node.features)
            .filter(|feature| matches!(feature.as_str(), "embedded-otp" | "embedded-elixir"))
            .collect::<Vec<_>>();
        if !archive_features.is_empty() {
            return Err(format!(
                "{name} must not enable embedded runtime archives; found {archive_features:?}"
            ));
        }

        if matches!(
            *name,
            "native-counter" | "native-supervision" | "process-homes" | "tokio-host"
        ) {
            let forbidden_native_packages = [
                "dreamvm",
                "dreamvm-interp",
                "dreamvm-ir",
                "dreamvm-loader",
                "dreamvm-code-server",
                "dreamvm-ets",
                "dreamvm-distribution",
                "dreamvm-port",
            ];
            let forbidden_found = graph
                .packages
                .iter()
                .map(|package| package.name.as_str())
                .filter(|name| {
                    forbidden_native_packages.contains(name)
                        || (name.starts_with("dreamvm-bif-") && *name != "dreamvm-bif-traits")
                })
                .collect::<Vec<_>>();
            if !forbidden_found.is_empty() {
                return Err(format!(
                    "native-only {name} graph links BEAM engine packages: {forbidden_found:?}"
                ));
            }
        }
    }

    let tokenboard_components = [
        (
            "Tokenboard services",
            "examples/tokenboard/native/services/Cargo.toml",
            "dreamvm-tokenboard",
            HashSet::from([
                ("dreamvm-native".to_owned(), DependencyKind::Normal),
                ("stats_alloc".to_owned(), DependencyKind::Development),
            ]),
        ),
        (
            "Tokenboard LiveView",
            "examples/tokenboard/native/liveview/Cargo.toml",
            "dreamvm-tokenboard-liveview",
            HashSet::from([
                ("dreamvm-liveview".to_owned(), DependencyKind::Normal),
                ("dreamvm-native".to_owned(), DependencyKind::Normal),
            ]),
        ),
    ];
    for (label, relative_manifest, package_name, expected_dependencies) in &tokenboard_components {
        let manifest = root.workspace_root.join(relative_manifest);
        let metadata = MetadataCommand::new()
            .manifest_path(&manifest)
            .no_deps()
            .exec()
            .map_err(|error| format!("could not read {label} metadata: {error}"))?;
        let package = metadata
            .packages
            .iter()
            .find(|package| package.name.as_str() == *package_name)
            .ok_or_else(|| format!("{label} must include {package_name}"))?;
        let found = dependencies(package);
        if &found != expected_dependencies {
            return Err(format!(
                "{label} must consume only public SDK crates: found {found:?}, expected {expected_dependencies:?}"
            ));
        }
    }

    // The workspace clippy pass exercises the default BEAM-enabled facade.
    // Check the native-only facade as a primary package too, so warnings in
    // feature-gated code fail the same gate instead of merely appearing while
    // the consumer fixtures compile.
    let native_clippy_status = Command::new("cargo")
        .current_dir(&root.workspace_root)
        .env("CARGO_TARGET_DIR", root.target_directory.as_str())
        .args([
            "clippy",
            "--frozen",
            "-p",
            "dreamvm-host-runtime",
            "-p",
            "dreamvm-native",
            "--no-default-features",
            "--features",
            "native-processes",
            "--all-targets",
            "--",
            "-D",
            "warnings",
        ])
        .status()
        .map_err(|error| format!("failed to lint the native-only SDK facade: {error}"))?;
    if !native_clippy_status.success() {
        return Err(format!(
            "native-only SDK facade lint failed (exit {})",
            native_clippy_status.code().unwrap_or(-1)
        ));
    }

    let host_runtime_status = Command::new("cargo")
        .current_dir(&root.workspace_root)
        .env("CARGO_TARGET_DIR", root.target_directory.as_str())
        .args([
            "test",
            "--frozen",
            "-p",
            "dreamvm-host-runtime",
            "--no-default-features",
            "--features",
            "native-processes",
        ])
        .status()
        .map_err(|error| format!("failed to run native-only host-runtime tests: {error}"))?;
    if !host_runtime_status.success() {
        return Err(format!(
            "native-only host-runtime tests failed (exit {})",
            host_runtime_status.code().unwrap_or(-1)
        ));
    }

    // Run this package by itself before the external workspace's BEAM
    // requester can unify features. This is the one-dependency proof that the
    // native-only facade, its derives, and its runtime behavior stand alone.
    let native_capability_status = Command::new("cargo")
        .current_dir(&root.workspace_root)
        .env("CARGO_TARGET_DIR", root.target_directory.as_str())
        .args([
            "test",
            "--frozen",
            "--manifest-path",
            manifest.as_str(),
            "-p",
            "native-capability-requester",
            "--all-targets",
        ])
        .status()
        .map_err(|error| format!("failed to run native-only SDK consumer: {error}"))?;
    if !native_capability_status.success() {
        return Err(format!(
            "native-only SDK consumer failed (exit {})",
            native_capability_status.code().unwrap_or(-1)
        ));
    }

    // Compile this library without dev dependencies first. The fixture exists
    // to catch macros accidentally resolving through its dev-only component.
    let normal_build = Command::new("cargo")
        .current_dir(&root.workspace_root)
        .env("CARGO_TARGET_DIR", root.target_directory.as_str())
        .args([
            "check",
            "--frozen",
            "--manifest-path",
            manifest.as_str(),
            "-p",
            "facade-dependency-kinds",
            "--lib",
        ])
        .status()
        .map_err(|error| format!("failed to check normal facade dependencies: {error}"))?;
    if !normal_build.success() {
        return Err(format!(
            "normal facade dependency check failed (exit {})",
            normal_build.code().unwrap_or(-1)
        ));
    }

    let status = Command::new("cargo")
        .current_dir(&root.workspace_root)
        .env("CARGO_TARGET_DIR", root.target_directory.as_str())
        .args([
            "test",
            "--frozen",
            "--manifest-path",
            manifest.as_str(),
            "--workspace",
            "--all-targets",
        ])
        .status()
        .map_err(|error| format!("failed to run external consumer check: {error}"))?;
    if !status.success() {
        return Err(format!(
            "external consumer check failed (exit {})",
            status.code().unwrap_or(-1)
        ));
    }

    for (name, _, _) in examples {
        let example_manifest = root
            .workspace_root
            .join(format!("examples/{name}/Cargo.toml"));
        let example_status = Command::new("cargo")
            .current_dir(&root.workspace_root)
            .env("CARGO_TARGET_DIR", root.target_directory.as_str())
            .args([
                "test",
                "--frozen",
                "--manifest-path",
                example_manifest.as_str(),
                "--all-targets",
            ])
            .status()
            .map_err(|error| format!("failed to run {name} example: {error}"))?;
        if !example_status.success() {
            return Err(format!(
                "{name} example failed (exit {})",
                example_status.code().unwrap_or(-1)
            ));
        }
    }

    for (label, relative_manifest, _, _) in tokenboard_components {
        let manifest = root.workspace_root.join(relative_manifest);
        let mut command = Command::new("cargo");
        command
            .current_dir(&root.workspace_root)
            .env("CARGO_TARGET_DIR", root.target_directory.as_str())
            .args([
                "test",
                "--frozen",
                "--manifest-path",
                manifest.as_str(),
                "--all-targets",
                "--config",
                "patch.crates-io.dreamvm-native.path=\"crates/dreamvm-native\"",
            ]);
        if label == "Tokenboard LiveView" {
            command.args([
                "--config",
                "patch.crates-io.dreamvm-liveview.path=\"crates/dreamvm-liveview\"",
            ]);
        }
        let status = command
            .status()
            .map_err(|error| format!("failed to run {label}: {error}"))?;
        if !status.success() {
            return Err(format!(
                "{label} failed (exit {})",
                status.code().unwrap_or(-1)
            ));
        }
    }

    eprintln!("check-sdk-consumer: ok");
    Ok(())
}

fn workspace_metadata() -> Result<cargo_metadata::Metadata, String> {
    MetadataCommand::new()
        .no_deps()
        .exec()
        .map_err(|error| format!("could not read workspace metadata: {error}"))
}

/// The workspace's real Cargo target directory.
///
/// Deliberately not `root.join("target")`. Every agent worktree redirects
/// `target-dir` to a per-slot disk through its local `.cargo/config.toml`, and
/// no environment variable reflects that file, so asking Cargo is the only
/// resolution that honours both it and `CARGO_TARGET_DIR`. Guessing in-tree
/// puts scratch on the wrong filesystem and looks for binaries that were built
/// somewhere else.
pub(crate) fn target_dir(root: &std::path::Path) -> std::path::PathBuf {
    if let Ok(metadata) = workspace_metadata() {
        return std::path::PathBuf::from(metadata.target_directory.as_str());
    }
    if let Some(dir) = std::env::var_os("CARGO_TARGET_DIR") {
        return std::path::PathBuf::from(dir);
    }
    root.join("target")
}

fn check_mixed_example_native_crate(
    metadata: &cargo_metadata::Metadata,
    example: &std::path::Path,
    native_crate: &str,
    label: &str,
) -> Result<(), String> {
    let facade_version = metadata
        .packages
        .iter()
        .find(|package| package.name.as_str() == "dreamvm-native")
        .map(|package| format!("={}", package.version))
        .ok_or_else(|| "workspace has no dreamvm-native package".to_owned())?;
    let native_manifest = std::fs::read_to_string(example.join(native_crate).join("Cargo.toml"))
        .map_err(|error| format!("cannot read {label} native manifest: {error}"))?;
    let native_manifest: toml::Value = toml::from_str(&native_manifest)
        .map_err(|error| format!("cannot parse {label} native manifest: {error}"))?;
    let dependencies = native_manifest
        .get("dependencies")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| format!("{label} native crate has no dependencies"))?;
    if dependencies.len() != 1
        || dependencies
            .get("dreamvm-native")
            .and_then(toml::Value::as_str)
            != Some(facade_version.as_str())
    {
        return Err(format!(
            "{label} native crate must depend only on dreamvm-native {facade_version}; found {dependencies:?}"
        ));
    }

    let rust_format = Command::new("cargo")
        .current_dir(example)
        .args([
            "fmt",
            "--manifest-path",
            &format!("{native_crate}/Cargo.toml"),
            "--",
            "--check",
        ])
        .status()
        .map_err(|error| format!("failed to check {label} Rust formatting: {error}"))?;
    if !rust_format.success() {
        return Err(format!("{label} Rust formatting check failed"));
    }
    Ok(())
}

fn build_distribution_cli(
    metadata: &cargo_metadata::Metadata,
    label: &str,
) -> Result<std::path::PathBuf, String> {
    let root = std::path::PathBuf::from(metadata.workspace_root.as_str());
    let cli_build = Command::new("cargo")
        .current_dir(&root)
        .args(["build", "-p", "dreamvm-cli"])
        .status()
        .map_err(|error| format!("failed to build the distribution CLI for {label}: {error}"))?;
    if !cli_build.success() {
        return Err(format!(
            "distribution CLI build for {label} failed (exit {})",
            cli_build.code().unwrap_or(-1)
        ));
    }
    Ok(std::path::PathBuf::from(metadata.target_directory.as_str())
        .join("debug")
        .join(format!("dreamvm{}", std::env::consts::EXE_SUFFIX)))
}

#[derive(Debug)]
pub(crate) enum BoundedCommandError {
    Io(std::io::Error),
    TimedOut {
        timeout: std::time::Duration,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    },
    /// The child's resident set crossed [`RSS_CEILING_KIB`] and it was killed.
    ///
    /// A wall-clock bound does not catch a runaway allocation: the run is
    /// making progress right up until the kernel intervenes. On 2026-08-10 a
    /// single `dreamvm` reached 216 GB resident on a 219 GB host under
    /// `logger_std_h_SUITE`, and the OOM killer took the whole session with
    /// it -- four agent lanes and an unfinished harvest. Killing one suite is
    /// strictly better than losing the host, and a named failure is evidence
    /// where an OOM is a mystery.
    OutOfMemory {
        peak_kib: u64,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    },
}

/// Resident-set ceiling for a bounded child, in KiB.
///
/// Deliberately far above any healthy suite and far below a host's memory: the
/// point is to separate "this workload is large" from "this workload does not
/// stop". 16 GiB is roughly two orders of magnitude above what a corpus suite
/// actually uses and an order of magnitude below the smallest host anyone runs
/// this on, so it cannot fire on ordinary work and cannot fail to fire on a
/// runaway.
const RSS_CEILING_KIB: u64 = 16 * 1024 * 1024;

/// The child's current resident set, in KiB, from `/proc/<pid>/statm`.
///
/// Linux-only by construction; anywhere else this returns `None` and the
/// ceiling is simply not enforced, which is the pre-existing behaviour rather
/// than a new failure mode.
fn resident_kib(pid: u32) -> Option<u64> {
    let statm = std::fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
    // Field 2 is resident pages. Pages, not bytes -- reading it as bytes
    // under-reports by the page size and would never trip the ceiling.
    let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    Some(pages.saturating_mul(4))
}

impl BoundedCommandError {
    /// Whatever the child had written before it was stopped.
    ///
    /// A killed run is not a run that produced nothing: a test driver writes
    /// its per-case progress as it goes, so the output captured up to the kill
    /// is exactly the prefix that did complete. Callers that record results
    /// keep it rather than discarding a partial measurement.
    ///
    /// An I/O failure is the harness losing the child rather than the child
    /// saying something, so there is nothing to recover.
    pub(crate) fn captured_output(&self) -> String {
        match self {
            Self::Io(_) => String::new(),
            Self::TimedOut { stdout, stderr, .. } | Self::OutOfMemory { stdout, stderr, .. } => {
                format!(
                    "{}{}",
                    String::from_utf8_lossy(stdout),
                    String::from_utf8_lossy(stderr)
                )
            }
        }
    }
}

impl std::fmt::Display for BoundedCommandError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(source) => source.fmt(formatter),
            Self::TimedOut {
                timeout,
                stdout,
                stderr,
            } => write!(
                formatter,
                "timed out after {timeout:?}:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(stdout),
                String::from_utf8_lossy(stderr)
            ),
            Self::OutOfMemory {
                peak_kib,
                stdout,
                stderr,
            } => write!(
                formatter,
                "killed after its resident set reached {} MiB (ceiling {} MiB): a run that grows \
                 without bound is a defect in what is being run, not a slow run\nstdout:\n{}\n\
                 stderr:\n{}",
                peak_kib / 1024,
                RSS_CEILING_KIB / 1024,
                String::from_utf8_lossy(stdout),
                String::from_utf8_lossy(stderr)
            ),
        }
    }
}

impl From<std::io::Error> for BoundedCommandError {
    fn from(source: std::io::Error) -> Self {
        Self::Io(source)
    }
}

fn collect_bounded_output(mut file: std::fs::File) -> std::io::Result<Vec<u8>> {
    use std::io::{Read, Seek};

    file.seek(std::io::SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub(crate) fn run_command_bounded(
    command: &mut Command,
    timeout: std::time::Duration,
) -> Result<std::process::Output, BoundedCommandError> {
    let stdout_file = tempfile::tempfile()?;
    let stderr_file = tempfile::tempfile()?;
    // Supervised, not a plain `Child`: the bounded command here is usually an
    // escript that starts one or more BEAM emulators, and `Child::kill`
    // signals the escript alone. Killing the whole process GROUP is what stops
    // a timed-out suite leaving an emulator spinning a core behind it. The
    // guard also covers the paths that never reach the loop's end -- the `?`
    // on the output reads below, and a panic anywhere in this function.
    let mut child = reaper::SupervisedChild::spawn(
        command
            // Null, not inherited. A child in its own process group is a
            // BACKGROUND group as far as the terminal is concerned, and a
            // background read from the tty raises `SIGTTIN` and stops the
            // process -- a hang where there used to be none. Every bounded
            // command here is a batch run that has no business reading a
            // terminal, so EOF is what it should see.
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(stdout_file.try_clone()?))
            .stderr(std::process::Stdio::from(stderr_file.try_clone()?)),
    )?;

    let deadline = std::time::Instant::now() + timeout;
    let mut timed_out = false;
    let mut peak_kib = 0u64;
    let mut out_of_memory = false;
    let mut poll_error = None;
    loop {
        match child.try_wait() {
            Ok(Some(_status)) => break,
            Ok(None) => {
                // Sampled on the same 10 ms tick as the deadline check. A
                // runaway allocation takes seconds to reach the ceiling, so
                // sampling cannot miss it, and reading one small proc file per
                // tick costs nothing next to running a BEAM suite.
                if let Some(kib) = resident_kib(child.id()) {
                    peak_kib = peak_kib.max(kib);
                    if kib > RSS_CEILING_KIB {
                        out_of_memory = true;
                        child.kill_group();
                        break;
                    }
                }
                let now = std::time::Instant::now();
                if now >= deadline {
                    timed_out = true;
                    child.kill_group();
                    break;
                }
                std::thread::sleep(
                    deadline
                        .saturating_duration_since(now)
                        .min(std::time::Duration::from_millis(10)),
                );
            }
            Err(source) => {
                poll_error = Some(source);
                child.kill_group();
                break;
            }
        }
    }

    // Kills whatever is left in the group before reaping, so a child that
    // exited cleanly while its own children did not still cannot leak them.
    let status = child.finish();
    let stdout = collect_bounded_output(stdout_file)?;
    let stderr = collect_bounded_output(stderr_file)?;
    if let Some(source) = poll_error {
        return Err(BoundedCommandError::Io(source));
    }
    let status = status?;
    if out_of_memory {
        return Err(BoundedCommandError::OutOfMemory {
            peak_kib,
            stdout,
            stderr,
        });
    }
    if timed_out {
        return Err(BoundedCommandError::TimedOut {
            timeout,
            stdout,
            stderr,
        });
    }

    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

fn check_source_free_erl_eval(
    example: &std::path::Path,
    output: &str,
    binary_stem: &str,
    eval: &str,
    expected_stdout: &str,
    label: &str,
) -> Result<(), String> {
    let clean = tempfile::tempdir()
        .map_err(|error| format!("cannot create clean {label} runtime directory: {error}"))?;
    let binary = clean
        .path()
        .join(format!("{binary_stem}{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(example.join(output), &binary)
        .map_err(|error| format!("cannot copy assembled {label} executable: {error}"))?;

    let mut runtime = Command::new(&binary);
    runtime
        .current_dir(clean.path())
        .env_clear()
        .env("PATH", clean.path())
        .env("HOME", clean.path())
        .env("ERL_LIBS", "")
        .args(["erl", "-noshell", "-eval", eval]);
    let runtime = run_command_bounded(&mut runtime, std::time::Duration::from_secs(120))
        .map_err(|error| format!("failed to run assembled {label} executable: {error}"))?;
    if !runtime.status.success() {
        return Err(format!(
            "assembled {label} executable failed (exit {}):\nstdout:\n{}\nstderr:\n{}",
            runtime.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&runtime.stdout),
            String::from_utf8_lossy(&runtime.stderr)
        ));
    }
    let stdout = String::from_utf8(runtime.stdout)
        .map_err(|error| format!("{label} example output was not UTF-8: {error}"))?;
    if stdout.trim() != expected_stdout {
        return Err(format!("unexpected {label} example output: {stdout:?}"));
    }
    let clean_entries = std::fs::read_dir(clean.path())
        .map_err(|error| format!("cannot inspect clean {label} runtime directory: {error}"))?
        .count();
    if clean_entries != 1 {
        return Err(format!(
            "clean {label} runtime directory contains {clean_entries} entries; expected only the executable"
        ));
    }
    Ok(())
}

fn write_supervised_counter_overlay(project: &std::path::Path, marker: &str) -> Result<(), String> {
    let source = project.join("lib/supervised_counter.ex");
    let resource = project.join("priv/overlay-marker.txt");
    std::fs::create_dir_all(source.parent().expect("source file has a parent"))
        .map_err(|error| format!("cannot create development overlay source directory: {error}"))?;
    std::fs::create_dir_all(resource.parent().expect("resource file has a parent"))
        .map_err(|error| format!("cannot create development overlay priv directory: {error}"))?;
    std::fs::write(
        source,
        format!(
            "defmodule SupervisedCounter do\n  def overlay_snapshot do\n    resource =\n      :supervised_counter\n      |> Application.app_dir(\"priv/overlay-marker.txt\")\n      |> File.read!()\n      |> String.trim()\n\n    {{{marker:?}, resource}}\n  end\nend\n"
        ),
    )
    .map_err(|error| format!("cannot write development overlay source: {error}"))?;
    std::fs::write(resource, format!("resource-{marker}\n"))
        .map_err(|error| format!("cannot write development overlay resource: {error}"))
}

fn run_supervised_counter_overlay(
    binary: &std::path::Path,
    project: &std::path::Path,
    marker: &str,
) -> Result<(), String> {
    let home = project.join("home");
    std::fs::create_dir_all(&home)
        .map_err(|error| format!("cannot create development overlay home: {error}"))?;
    let output = Command::new(binary)
        .current_dir(project)
        .env_clear()
        .env("HOME", &home)
        .env("PATH", project)
        .args([
            "mix",
            "run",
            "--no-start",
            "-e",
            "IO.puts(\"DREAM_OVERLAY=#{inspect(SupervisedCounter.overlay_snapshot())}\")",
        ])
        .output()
        .map_err(|error| format!("failed to run assembled development overlay: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "assembled development overlay failed (exit {}):\nstdout:\n{}\nstderr:\n{}",
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let expected = format!("DREAM_OVERLAY={{\"{marker}\", \"resource-{marker}\"}}");
    if !stdout.lines().any(|line| line == expected) {
        return Err(format!(
            "assembled development overlay did not load {expected:?}:\n{stdout}"
        ));
    }
    Ok(())
}

fn check_supervised_counter_development_overlay(example: &std::path::Path) -> Result<(), String> {
    let project = tempfile::tempdir()
        .map_err(|error| format!("cannot create development overlay project: {error}"))?;
    std::fs::copy(example.join("mix.exs"), project.path().join("mix.exs"))
        .map_err(|error| format!("cannot copy development overlay mix.exs: {error}"))?;
    let binary = example.join(format!("build/bin/dreamvm{}", std::env::consts::EXE_SUFFIX));

    write_supervised_counter_overlay(project.path(), "source-one")?;
    run_supervised_counter_overlay(&binary, project.path(), "source-one")?;

    // Mix detects source freshness from filesystem metadata. Cross a complete
    // timestamp tick so filesystems with one-second precision cannot reuse the
    // first compilation accidentally.
    std::thread::sleep(std::time::Duration::from_millis(1_100));
    write_supervised_counter_overlay(project.path(), "source-two")?;
    run_supervised_counter_overlay(&binary, project.path(), "source-two")
}

fn cmd_check_supervised_counter() -> Result<(), String> {
    let metadata = workspace_metadata()?;
    let root = std::path::PathBuf::from(metadata.workspace_root.as_str());
    let example = root.join("examples/supervised-counter");
    check_mixed_example_native_crate(&metadata, &example, "native/counter", "supervised-counter")?;

    let elixir_format = Command::new("mise")
        .current_dir(&example)
        .args(["exec", "--", "mix", "format", "--check-formatted"])
        .status()
        .map_err(|error| {
            format!("failed to check supervised-counter Elixir formatting: {error}")
        })?;
    if !elixir_format.success() {
        return Err("supervised-counter Elixir formatting check failed".to_owned());
    }

    let dreamvm = build_distribution_cli(&metadata, "supervised-counter")?;
    let assembly = Command::new(&dreamvm)
        .current_dir(&example)
        .args([
            "build",
            "--manifest",
            "dream.build.toml",
            "--locked",
            "--eject",
            "build/assembled",
            "--output",
            "build/bin/dreamvm",
        ])
        .status()
        .map_err(|error| format!("failed to assemble supervised-counter: {error}"))?;
    if !assembly.success() {
        return Err(format!(
            "supervised-counter assembly failed (exit {})",
            assembly.code().unwrap_or(-1)
        ));
    }

    let generated_manifest = std::fs::read_to_string(example.join("build/assembled/Cargo.toml"))
        .map_err(|error| format!("cannot read generated supervised-counter manifest: {error}"))?;
    if !generated_manifest
        .contains("supervised-counter-native = { path = \"../../native/counter\" }")
    {
        return Err(
            "supervised-counter's generated native dependency is not application-relative"
                .to_owned(),
        );
    }

    check_supervised_counter_development_overlay(&example)?;

    let tests = Command::new("mise")
        .current_dir(&example)
        .args(["exec", "--", "mix", "test", "--no-start"])
        .status()
        .map_err(|error| format!("failed to run supervised-counter Mix test: {error}"))?;
    if !tests.success() {
        return Err(format!(
            "supervised-counter Mix test failed (exit {})",
            tests.code().unwrap_or(-1)
        ));
    }

    eprintln!("check-supervised-counter: ok");
    Ok(())
}

fn cmd_check_erlang_interop() -> Result<(), String> {
    let metadata = workspace_metadata()?;
    let root = std::path::PathBuf::from(metadata.workspace_root.as_str());
    let example = root.join("examples/erlang-interop");
    check_mixed_example_native_crate(&metadata, &example, "native/counter", "Erlang interop")?;

    let rebar3 = preflight::pinned_rebar3(&root)?;
    let rebar3_dir = rebar3
        .parent()
        .ok_or_else(|| format!("pinned rebar3 path has no parent: {}", rebar3.display()))?;
    let mut build_paths = vec![rebar3_dir.to_path_buf()];
    build_paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let build_path = std::env::join_paths(build_paths)
        .map_err(|error| format!("cannot prepare the Erlang example build PATH: {error}"))?;

    let dreamvm = build_distribution_cli(&metadata, "Erlang interop")?;
    let output = format!("build/bin/erlang-interop{}", std::env::consts::EXE_SUFFIX);
    let assembly = Command::new(&dreamvm)
        .current_dir(&example)
        .env("PATH", build_path)
        .args([
            "build",
            "--manifest",
            "dream.build.toml",
            "--locked",
            "--eject",
            "build/assembled",
            "--output",
            output.as_str(),
        ])
        .status()
        .map_err(|error| format!("failed to assemble Erlang interop example: {error}"))?;
    if !assembly.success() {
        return Err(format!(
            "Erlang interop assembly failed (exit {})",
            assembly.code().unwrap_or(-1)
        ));
    }

    let generated_manifest = std::fs::read_to_string(example.join("build/assembled/Cargo.toml"))
        .map_err(|error| format!("cannot read generated Erlang interop manifest: {error}"))?;
    if !generated_manifest.contains("erlang-interop-native = { path = \"../../native/counter\" }") {
        return Err(
            "Erlang interop's generated native dependency is not application-relative".to_owned(),
        );
    }

    let eval = "Result=erlang_interop:run(), {40,42}=Result, Snapshot=erlang_interop:development_snapshot(), {source_baseline,<<\"resource-baseline\\n\">>}=Snapshot, io:format(\"ERLANG_RUST=~p~nDREAM_REBAR_BASELINE=~p~nREBAR3=~p~n\", [Result,Snapshot,os:find_executable(\"rebar3\")]), halt(0).";
    check_source_free_erl_eval(
        &example,
        &output,
        "erlang-interop",
        eval,
        "ERLANG_RUST={40,42}\nDREAM_REBAR_BASELINE={source_baseline,<<\"resource-baseline\\n\">>}\nREBAR3=false",
        "Erlang",
    )?;

    check_erlang_interop_development_overlay(&example, &output, &rebar3)?;

    eprintln!("check-erlang-interop: ok");
    Ok(())
}

fn write_erlang_interop_overlay(project: &std::path::Path, generation: &str) -> Result<(), String> {
    let source = project.join("src/erlang_interop.erl");
    let resource = project.join("priv/overlay-marker.txt");
    std::fs::create_dir_all(source.parent().expect("source file has a parent"))
        .map_err(|error| format!("cannot create Erlang overlay source directory: {error}"))?;
    std::fs::create_dir_all(resource.parent().expect("resource file has a parent"))
        .map_err(|error| format!("cannot create Erlang overlay priv directory: {error}"))?;
    std::fs::write(
        source,
        format!(
            "-module(erlang_interop).\n\n-export([run/0, development_snapshot/0]).\n\n-spec run() -> {{integer(), integer()}}.\nrun() ->\n    {{ok, Counter}} = dreamvm:spawn_native(erlang_counter, [], counter),\n    {{count, First}} = gen_server:call(Counter, {{increment, 40}}),\n    {{count, Second}} = gen_server:call(Counter, {{increment, 2}}),\n    {{First, Second}}.\n\n-spec development_snapshot() -> {{atom(), binary()}}.\ndevelopment_snapshot() ->\n    Priv = code:priv_dir(erlang_interop),\n    {{ok, Resource}} = file:read_file(filename:join(Priv, \"overlay-marker.txt\")),\n    {{source_{generation}, Resource}}.\n"
        ),
    )
    .map_err(|error| format!("cannot write Erlang overlay source: {error}"))?;
    std::fs::write(resource, format!("resource-{generation}\n"))
        .map_err(|error| format!("cannot write Erlang overlay resource: {error}"))
}

fn compile_erlang_interop_overlay(
    binary: &std::path::Path,
    rebar3: &std::path::Path,
    project: &std::path::Path,
) -> Result<(), String> {
    let home = project.join("home");
    let cache = project.join("cache");
    let empty_path = project.join("empty-path");
    for directory in [&home, &cache, &empty_path] {
        std::fs::create_dir_all(directory).map_err(|error| {
            format!(
                "cannot create Erlang development directory {}: {error}",
                directory.display()
            )
        })?;
    }

    // Invoke the external rebar3 archive explicitly through the assembled
    // executable's escript command. The empty host PATH makes a system
    // erl/erlc impossible to use accidentally; DREAM adds only its own
    // compatibility commands while the embedded VM is running.
    let output = Command::new(binary)
        .current_dir(project)
        .env_clear()
        .env("HOME", &home)
        .env("PATH", &empty_path)
        .env("REBAR_CACHE_DIR", &cache)
        .arg("escript")
        .arg(rebar3)
        .arg("compile")
        .output()
        .map_err(|error| format!("failed to compile Erlang development overlay: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "Erlang development overlay compilation failed (exit {}):\nstdout:\n{}\nstderr:\n{}",
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(())
}

fn run_erlang_interop_overlay(
    binary: &std::path::Path,
    project: &std::path::Path,
    generation: &str,
) -> Result<(), String> {
    let ebin = project.join("_build/default/lib/erlang_interop/ebin");
    let output = Command::new(binary)
        .current_dir(project)
        .env_clear()
        .env("HOME", project.join("home"))
        .env("PATH", project.join("empty-path"))
        .arg("erl")
        .arg("-pa")
        .arg(&ebin)
        .args([
            "-noshell",
            "-eval",
            "io:format(\"DREAM_REBAR_RUST=~p~nDREAM_REBAR_OVERLAY=~p~n\", [erlang_interop:run(),erlang_interop:development_snapshot()]), halt(0).",
        ])
        .output()
        .map_err(|error| format!("failed to run Erlang development overlay: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "Erlang development overlay failed (exit {}):\nstdout:\n{}\nstderr:\n{}",
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let expected_rust = "DREAM_REBAR_RUST={40,42}";
    let expected_overlay =
        format!("DREAM_REBAR_OVERLAY={{source_{generation},<<\"resource-{generation}\\n\">>}}");
    if !stdout.lines().any(|line| line == expected_rust)
        || !stdout.lines().any(|line| line == expected_overlay)
    {
        return Err(format!(
            "Erlang development overlay did not load {expected_rust:?} and {expected_overlay:?}:\n{stdout}"
        ));
    }
    Ok(())
}

fn check_erlang_interop_development_overlay(
    example: &std::path::Path,
    output: &str,
    rebar3: &std::path::Path,
) -> Result<(), String> {
    let project = tempfile::tempdir()
        .map_err(|error| format!("cannot create Erlang development project: {error}"))?;
    for file in ["rebar.config", "rebar.lock"] {
        std::fs::copy(example.join(file), project.path().join(file)).map_err(|error| {
            format!("cannot copy Erlang development project file {file}: {error}")
        })?;
    }
    std::fs::create_dir_all(project.path().join("src"))
        .map_err(|error| format!("cannot create Erlang development src directory: {error}"))?;
    std::fs::copy(
        example.join("src/erlang_interop.app.src"),
        project.path().join("src/erlang_interop.app.src"),
    )
    .map_err(|error| format!("cannot copy Erlang application resource: {error}"))?;

    let binary = example.join(output);
    write_erlang_interop_overlay(project.path(), "one")?;
    compile_erlang_interop_overlay(&binary, rebar3, project.path())?;
    run_erlang_interop_overlay(&binary, project.path(), "one")?;

    // Cross a complete timestamp tick so filesystems with one-second source
    // mtimes cannot mistake the second revision for the first.
    std::thread::sleep(std::time::Duration::from_millis(1_100));
    write_erlang_interop_overlay(project.path(), "two")?;
    compile_erlang_interop_overlay(&binary, rebar3, project.path())?;
    run_erlang_interop_overlay(&binary, project.path(), "two")
}

fn cmd_check_native_extension() -> Result<(), String> {
    let metadata = workspace_metadata()?;
    let root = std::path::PathBuf::from(metadata.workspace_root.as_str());
    let example = root.join("examples/native-extension");
    check_mixed_example_native_crate(&metadata, &example, "native/extension", "native extension")?;

    let rebar3 = preflight::pinned_rebar3(&root)?;
    let rebar3_dir = rebar3
        .parent()
        .ok_or_else(|| format!("pinned rebar3 path has no parent: {}", rebar3.display()))?;
    let mut build_paths = vec![rebar3_dir.to_path_buf()];
    build_paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let build_path = std::env::join_paths(build_paths)
        .map_err(|error| format!("cannot prepare the native extension build PATH: {error}"))?;

    let dreamvm = build_distribution_cli(&metadata, "native extension")?;
    let output = format!("build/bin/native-extension{}", std::env::consts::EXE_SUFFIX);
    let assembly = Command::new(&dreamvm)
        .current_dir(&example)
        .env("PATH", build_path)
        .args([
            "build",
            "--manifest",
            "dream.build.toml",
            "--locked",
            "--eject",
            "build/assembled",
            "--output",
            output.as_str(),
        ])
        .status()
        .map_err(|error| format!("failed to assemble native extension example: {error}"))?;
    if !assembly.success() {
        return Err(format!(
            "native extension assembly failed (exit {})",
            assembly.code().unwrap_or(-1)
        ));
    }

    let generated_manifest = std::fs::read_to_string(example.join("build/assembled/Cargo.toml"))
        .map_err(|error| format!("cannot read generated native extension manifest: {error}"))?;
    if !generated_manifest
        .contains("native-extension-native = { path = \"../../native/extension\" }")
    {
        return Err(
            "native extension's generated dependency is not application-relative".to_owned(),
        );
    }

    let census = Command::new(example.join(&output))
        .args(["inspect", "native-costs", "--json"])
        .output()
        .map_err(|error| format!("cannot run assembled native-cost census: {error}"))?;
    if !census.status.success() {
        return Err(format!(
            "assembled native-cost census failed (exit {}):\n{}",
            census.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&census.stderr)
        ));
    }
    let census: serde_json::Value = serde_json::from_slice(&census.stdout)
        .map_err(|error| format!("assembled native-cost census is not JSON: {error}"))?;
    let entries = census["entries"]
        .as_array()
        .ok_or_else(|| "assembled native-cost census has no entries array".to_owned())?;
    if !entries.iter().any(|entry| {
        entry["native_impl"] == "native-extension-native"
            && entry["module"] == "native_extension"
            && entry["function"] == "add"
            && entry["pole"] == "env"
    }) {
        return Err(
            "assembled native-cost census omitted native-extension-native's env BIF".to_owned(),
        );
    }
    let build_natives = census["build"]["natives"]
        .as_array()
        .ok_or_else(|| "assembled native-cost census omitted generated BuildInfo".to_owned())?;
    if !build_natives
        .iter()
        .any(|native| native["name"] == "native-extension-native")
    {
        return Err(
            "assembled native-cost census BuildInfo omitted native-extension-native".to_owned(),
        );
    }

    let eval = "{ok,_}=application:ensure_all_started(native_extension_demo), {3,7,7}=native_extension_demo:run(), io:format(\"NATIVE_EXTENSION={3,7,7}~n\"), halt(0).";
    check_source_free_erl_eval(
        &example,
        &output,
        "native-extension",
        eval,
        "NATIVE_EXTENSION={3,7,7}",
        "native extension",
    )?;

    eprintln!("check-native-extension: ok");
    Ok(())
}

fn cmd_check_ported_nif() -> Result<(), String> {
    let metadata = workspace_metadata()?;
    let root = std::path::PathBuf::from(metadata.workspace_root.as_str());
    let example = root.join("examples/ported-nif");
    check_mixed_example_native_crate(&metadata, &example, "native/dream", "ported NIF")?;

    let rustler_format = Command::new("cargo")
        .current_dir(&example)
        .args([
            "fmt",
            "--manifest-path",
            "native/rustler/Cargo.toml",
            "--",
            "--check",
        ])
        .status()
        .map_err(|error| format!("failed to check Rustler oracle formatting: {error}"))?;
    if !rustler_format.success() {
        return Err("Rustler oracle formatting check failed".to_owned());
    }

    let elixir_format = Command::new("mise")
        .current_dir(&example)
        .args(["exec", "--", "mix", "format", "--check-formatted"])
        .status()
        .map_err(|error| format!("failed to check ported-NIF Elixir formatting: {error}"))?;
    if !elixir_format.success() {
        return Err("ported-NIF Elixir formatting check failed".to_owned());
    }

    let rustler_target =
        std::path::PathBuf::from(metadata.target_directory.as_str()).join("ported-nif-rustler");
    let rustler_build = Command::new("cargo")
        .current_dir(&example)
        .args([
            "build",
            "--locked",
            "--manifest-path",
            "native/rustler/Cargo.toml",
            "--target-dir",
        ])
        .arg(&rustler_target)
        .status()
        .map_err(|error| format!("failed to build the Rustler oracle: {error}"))?;
    if !rustler_build.success() {
        return Err(format!(
            "Rustler oracle build failed (exit {})",
            rustler_build.code().unwrap_or(-1)
        ));
    }

    let mix_build = example.join("_build");
    if mix_build.exists() {
        std::fs::remove_dir_all(&mix_build)
            .map_err(|error| format!("cannot clear the ported-NIF Mix build: {error}"))?;
    }
    let mix_compile = Command::new("mise")
        .current_dir(&example)
        .env("MIX_ENV", "dev")
        .args(["exec", "--", "mix", "compile"])
        .status()
        .map_err(|error| format!("failed to compile the ported-NIF wrapper: {error}"))?;
    if !mix_compile.success() {
        return Err(format!(
            "ported-NIF wrapper compilation failed (exit {})",
            mix_compile.code().unwrap_or(-1)
        ));
    }

    let oracle_library = rustler_target.join("debug").join(format!(
        "{}ported_nif_rustler{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ));
    let oracle_priv = mix_build.join("dev/lib/ported_nif/priv");
    std::fs::create_dir_all(&oracle_priv)
        .map_err(|error| format!("cannot create the Rustler oracle priv directory: {error}"))?;
    std::fs::copy(
        &oracle_library,
        oracle_priv.join(format!(
            "{}ported_nif{}",
            std::env::consts::DLL_PREFIX,
            std::env::consts::DLL_SUFFIX
        )),
    )
    .map_err(|error| {
        format!(
            "cannot install Rustler oracle library {}: {error}",
            oracle_library.display()
        )
    })?;

    // The probe traces delivery to `logger_proxy` itself. Remove only the
    // downstream console handler so its timestamped rendering cannot pollute
    // this exact stdout oracle.
    let oracle_expr = "Application.ensure_all_started(:ported_nif); corpus = PortedNif.verify!(); {bytes, referenced, copied} = PortedNif.subbinary_representation_probe(); thresholds = PortedNif.subbinary_threshold_probe(); lifecycle = PortedNif.load_nif_lifecycle_probe(); init_report = PortedNif.rustler_init_report_probe(); leaf = PortedNif.rustler_leaf_probe(); scheduler_thread = PortedNif.rustler_scheduler_thread_probe(); serde = PortedNif.rustler_serde_probe(); resource_generation = {PortedNif.rustler_resource_binary_probe(), PortedNif.rustler_resource_generation_probe()}; dirty_vm = PortedNif.rustler_dirty_vm_probe(); :ok = :logger.remove_handler(:default); rustler_logger = PortedNif.rustler_logger_dependency_probe(); IO.puts(\"PORTED_NIF=\" <> Base.encode64(:erlang.term_to_binary(corpus))); IO.puts(\"PORTED_NIF_SUBBINARY=#{bytes}/#{referenced}/#{copied}\"); IO.puts(\"PORTED_NIF_SUBBINARY_THRESHOLDS=\" <> Base.encode64(:erlang.term_to_binary(thresholds))); IO.puts(\"PORTED_NIF_LOAD_LIFECYCLE=\" <> Base.encode64(:erlang.term_to_binary(lifecycle))); IO.puts(\"PORTED_NIF_INIT=\" <> Base.encode64(:erlang.term_to_binary(init_report))); IO.puts(\"PORTED_NIF_LEAF=\" <> Base.encode64(:erlang.term_to_binary(leaf))); IO.puts(\"PORTED_NIF_SCHEDULER_THREAD=\" <> Base.encode64(:erlang.term_to_binary(scheduler_thread))); IO.puts(\"PORTED_NIF_SERDE=\" <> Base.encode64(:erlang.term_to_binary(serde))); IO.puts(\"PORTED_NIF_RESOURCE_GENERATION=\" <> Base.encode64(:erlang.term_to_binary(resource_generation))); IO.puts(\"PORTED_NIF_DIRTY_VM=\" <> Base.encode64(:erlang.term_to_binary(dirty_vm))); IO.puts(\"PORTED_NIF_RUSTLER_LOGGER=\" <> Base.encode64(:erlang.term_to_binary(rustler_logger)))";
    let oracle = Command::new("mise")
        .current_dir(&example)
        .env("MIX_ENV", "dev")
        .args(["exec", "--", "mix", "run", "--no-start", "-e", oracle_expr])
        .output()
        .map_err(|error| format!("failed to run the Rustler oracle: {error}"))?;
    if !oracle.status.success() {
        return Err(format!(
            "Rustler oracle failed (exit {}):\nstdout:\n{}\nstderr:\n{}",
            oracle.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&oracle.stdout),
            String::from_utf8_lossy(&oracle.stderr)
        ));
    }
    let oracle_stdout = String::from_utf8(oracle.stdout)
        .map_err(|error| format!("Rustler oracle output was not UTF-8: {error}"))?;
    let mut oracle_lines = oracle_stdout.lines();
    let expected = oracle_lines.next().unwrap_or_default();
    let stock_subbinary = oracle_lines.next().unwrap_or_default();
    let stock_subbinary_thresholds = oracle_lines.next().unwrap_or_default();
    let stock_lifecycle = oracle_lines.next().unwrap_or_default();
    let stock_init = oracle_lines.next().unwrap_or_default();
    let stock_leaf = oracle_lines.next().unwrap_or_default();
    let stock_scheduler_thread = oracle_lines.next().unwrap_or_default();
    let stock_serde = oracle_lines.next().unwrap_or_default();
    let stock_resource_generation = oracle_lines.next().unwrap_or_default();
    let stock_dirty_vm = oracle_lines.next().unwrap_or_default();
    let stock_rustler_logger = oracle_lines.next().unwrap_or_default();
    if !expected.starts_with("PORTED_NIF=")
        || stock_subbinary != "PORTED_NIF_SUBBINARY=128/1048576/128"
        || !stock_subbinary_thresholds.starts_with("PORTED_NIF_SUBBINARY_THRESHOLDS=")
        || !stock_lifecycle.starts_with("PORTED_NIF_LOAD_LIFECYCLE=")
        || !stock_init.starts_with("PORTED_NIF_INIT=")
        || !stock_leaf.starts_with("PORTED_NIF_LEAF=")
        || !stock_scheduler_thread.starts_with("PORTED_NIF_SCHEDULER_THREAD=")
        || !stock_serde.starts_with("PORTED_NIF_SERDE=")
        || !stock_resource_generation.starts_with("PORTED_NIF_RESOURCE_GENERATION=")
        || !stock_dirty_vm.starts_with("PORTED_NIF_DIRTY_VM=")
        || !stock_rustler_logger.starts_with("PORTED_NIF_RUSTLER_LOGGER=")
        || oracle_lines.next().is_some()
    {
        return Err(format!(
            "unexpected Rustler oracle output: {oracle_stdout:?}"
        ));
    }

    // Keep scheduler-owned resource lifecycle proofs separate from the value
    // corpus: they are asynchronous output, not return-value codecs.
    // This second invocation reuses the already-built stock shared library.
    let resource_lifecycle_oracle_expr = "Application.ensure_all_started(:ported_nif); destructor = PortedNif.rustler_resource_destructor_probe(); stateful = PortedNif.rustler_stateful_resource_probe(); IO.puts(\"PORTED_NIF_RESOURCE_DESTRUCTOR=\" <> Base.encode64(:erlang.term_to_binary(destructor))); IO.puts(\"PORTED_NIF_STATEFUL_RESOURCE=\" <> Base.encode64(:erlang.term_to_binary(stateful)))";
    let resource_lifecycle_oracle = Command::new("mise")
        .current_dir(&example)
        .env("MIX_ENV", "dev")
        .args([
            "exec",
            "--",
            "mix",
            "run",
            "--no-start",
            "-e",
            resource_lifecycle_oracle_expr,
        ])
        .output()
        .map_err(|error| format!("failed to run the Rustler resource lifecycle oracle: {error}"))?;
    if !resource_lifecycle_oracle.status.success() {
        return Err(format!(
            "Rustler resource lifecycle oracle failed (exit {}):\nstdout:\n{}\nstderr:\n{}",
            resource_lifecycle_oracle.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&resource_lifecycle_oracle.stdout),
            String::from_utf8_lossy(&resource_lifecycle_oracle.stderr)
        ));
    }
    let stock_resource_lifecycle = String::from_utf8(resource_lifecycle_oracle.stdout)
        .map_err(|error| format!("Rustler resource lifecycle output was not UTF-8: {error}"))?;
    let mut stock_resource_lines = stock_resource_lifecycle.lines();
    let stock_resource_destructor = stock_resource_lines.next().unwrap_or_default();
    let stock_stateful_resource = stock_resource_lines.next().unwrap_or_default();
    if !stock_resource_destructor.starts_with("PORTED_NIF_RESOURCE_DESTRUCTOR=")
        || !stock_stateful_resource.starts_with("PORTED_NIF_STATEFUL_RESOURCE=")
        || stock_resource_lines.next().is_some()
    {
        return Err(format!(
            "unexpected Rustler resource lifecycle oracle output: {stock_resource_lifecycle:?}"
        ));
    }

    // Do not let the stock-BEAM shared library enter the assembled artifact.
    // The DREAM half must succeed only through its linked native registration.
    std::fs::remove_dir_all(&mix_build)
        .map_err(|error| format!("cannot clear the Rustler oracle build: {error}"))?;

    let dreamvm = build_distribution_cli(&metadata, "ported NIF")?;
    let output = format!("build/bin/ported-nif{}", std::env::consts::EXE_SUFFIX);
    let assembly = Command::new(&dreamvm)
        .current_dir(&example)
        .args([
            "build",
            "--manifest",
            "dream.build.toml",
            "--locked",
            "--eject",
            "build/assembled",
            "--output",
            output.as_str(),
        ])
        .status()
        .map_err(|error| format!("failed to assemble the ported-NIF example: {error}"))?;
    if !assembly.success() {
        return Err(format!(
            "ported-NIF assembly failed (exit {})",
            assembly.code().unwrap_or(-1)
        ));
    }

    let generated_manifest = std::fs::read_to_string(example.join("build/assembled/Cargo.toml"))
        .map_err(|error| format!("cannot read generated ported-NIF manifest: {error}"))?;
    if !generated_manifest.contains("ported-nif-dream = { path = \"../../native/dream\" }") {
        return Err("ported-NIF generated dependency is not application-relative".to_owned());
    }

    let eval = "{ok,_}=application:ensure_all_started(ported_nif), Corpus='Elixir.PortedNif':'verify!'(), {Bytes,Referenced,Copied}='Elixir.PortedNif':subbinary_representation_probe(), Encoded=base64:encode(term_to_binary(Corpus)), io:format(\"PORTED_NIF=~s~nPORTED_NIF_SUBBINARY=~B/~B/~B~n\", [Encoded,Bytes,Referenced,Copied]), halt(0).";
    let native_expected = format!("{expected}\nPORTED_NIF_SUBBINARY=128/128/128");
    check_source_free_erl_eval(
        &example,
        &output,
        "ported-nif",
        eval,
        &native_expected,
        "ported NIF",
    )?;

    // ---- The headline: the UNMODIFIED Rustler crate, built THROUGH DREAM ----
    //
    // The very same `native/rustler/src/lib.rs` the stock-BEAM oracle compiled
    // (byte-for-byte) is linked into a DREAM executable via the `rustler`
    // drop-in shim: the generator injects `[patch.crates-io] rustler = <shim>`
    // for the `rustler_shim = true` crate. It must produce the identical corpus
    // ETF the real-BEAM oracle did.
    let rustler_output = format!(
        "build/bin/ported-nif-rustler{}",
        std::env::consts::EXE_SUFFIX
    );
    let rustler_assembly = Command::new(&dreamvm)
        .current_dir(&example)
        .args([
            "build",
            "--manifest",
            "dream.build.rustler.toml",
            "--locked",
            "--eject",
            "build/assembled-rustler",
            "--output",
            rustler_output.as_str(),
        ])
        .status()
        .map_err(|error| {
            format!("failed to assemble the Rustler-through-DREAM example: {error}")
        })?;
    if !rustler_assembly.success() {
        return Err(format!(
            "Rustler-through-DREAM assembly failed (exit {})",
            rustler_assembly.code().unwrap_or(-1)
        ));
    }

    let rustler_manifest = std::fs::read_to_string(
        example.join("build/assembled-rustler/Cargo.toml"),
    )
    .map_err(|error| format!("cannot read generated Rustler-through-DREAM manifest: {error}"))?;
    if !rustler_manifest.contains("ported-nif-rustler = { path = \"../../native/rustler\" }") {
        return Err("Rustler-through-DREAM dependency is not application-relative".to_owned());
    }
    if !rustler_manifest
        .contains("rustler = { path = \".dreamvm/source/dreamvm/crates/dreamvm-rustler-shim\" }")
    {
        return Err(
            "generator did not inject the [patch.crates-io] rustler shim redirect".to_owned(),
        );
    }

    let compatibility = Command::new(example.join(&rustler_output))
        .args(["inspect", "rustler-compatibility", "--json"])
        .output()
        .map_err(|error| format!("cannot run assembled Rustler compatibility report: {error}"))?;
    if !compatibility.status.success() {
        return Err(format!(
            "assembled Rustler compatibility report failed (exit {}):\n{}",
            compatibility.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&compatibility.stderr)
        ));
    }
    let compatibility: serde_json::Value = serde_json::from_slice(&compatibility.stdout)
        .map_err(|error| format!("assembled Rustler compatibility report is not JSON: {error}"))?;
    if compatibility["schema_version"] != 1
        || compatibility["profile"] != "rustler-0.37.4-high-level-source-shim"
        || !compatibility["build"].is_object()
    {
        return Err(
            "assembled Rustler compatibility report omitted its v1 profile/build identity"
                .to_owned(),
        );
    }
    let rustler_crate = compatibility["crates"]
        .as_array()
        .and_then(|crates| {
            crates
                .iter()
                .find(|krate| krate["native_impl"] == "ported-nif-rustler")
        })
        .ok_or_else(|| {
            "assembled Rustler compatibility report omitted ported-nif-rustler".to_owned()
        })?;
    if rustler_crate["manifest"]["rustler_shim"] != true
        || rustler_crate["linked_rustler_surface"] != true
    {
        return Err(
            "assembled Rustler compatibility report did not correlate the manifest shim choice with linked inventory"
                .to_owned(),
        );
    }
    let rustler_module = rustler_crate["modules"]
        .as_array()
        .and_then(|modules| {
            modules
                .iter()
                .find(|module| module["module"] == "Elixir.PortedNif.Native")
        })
        .ok_or_else(|| {
            "assembled Rustler compatibility report omitted Elixir.PortedNif.Native".to_owned()
        })?;
    if rustler_module["interception"]["load_callback"] != true {
        return Err(
            "assembled Rustler compatibility report omitted the linked load callback".to_owned(),
        );
    }
    let reported_nifs = rustler_module["nifs"]
        .as_array()
        .ok_or_else(|| "assembled Rustler compatibility report omitted NIF rows".to_owned())?;
    if reported_nifs.is_empty()
        || !reported_nifs.iter().all(|nif| {
            nif["evaluated_shape"] == "constant"
                && nif["evaluated_constant"] == 1
                && nif["disposition"] == "rustler-report-only"
        })
        || !reported_nifs
            .iter()
            .any(|nif| nif["schedule"] == "dirty-cpu")
        || !reported_nifs
            .iter()
            .any(|nif| nif["schedule"] == "dirty-io")
    {
        return Err(
            "assembled Rustler compatibility report did not preserve the linked NIF schedule/fixed report-only cost state"
                .to_owned(),
        );
    }
    let reported_resources = rustler_module["resources"]
        .as_array()
        .ok_or_else(|| "assembled Rustler compatibility report omitted resource rows".to_owned())?;
    if !reported_resources
        .iter()
        .any(|resource| resource["custom_destructor"] == true)
        || !reported_resources
            .iter()
            .any(|resource| resource["down_callback"] == true)
    {
        return Err(
            "assembled Rustler compatibility report omitted resource callback flags".to_owned(),
        );
    }

    let rustler_eval = "{ok,_}=application:ensure_all_started(ported_nif), Corpus='Elixir.PortedNif':'verify!'(), {Bytes,Referenced,Copied}='Elixir.PortedNif':subbinary_representation_probe(), Thresholds='Elixir.PortedNif':subbinary_threshold_probe(), Lifecycle='Elixir.PortedNif':load_nif_lifecycle_probe(), InitReport='Elixir.PortedNif':rustler_init_report_probe(), Leaf='Elixir.PortedNif':rustler_leaf_probe(), SchedulerThread='Elixir.PortedNif':rustler_scheduler_thread_probe(), Serde='Elixir.PortedNif':rustler_serde_probe(), ResourceGeneration={'Elixir.PortedNif':rustler_resource_binary_probe(),'Elixir.PortedNif':rustler_resource_generation_probe()}, DirtyVm='Elixir.PortedNif':rustler_dirty_vm_probe(), ok=logger:remove_handler(default), RustlerLogger='Elixir.PortedNif':rustler_logger_dependency_probe(), Encoded=base64:encode(term_to_binary(Corpus)), ThresholdsEncoded=base64:encode(term_to_binary(Thresholds)), LifecycleEncoded=base64:encode(term_to_binary(Lifecycle)), InitEncoded=base64:encode(term_to_binary(InitReport)), LeafEncoded=base64:encode(term_to_binary(Leaf)), SchedulerThreadEncoded=base64:encode(term_to_binary(SchedulerThread)), SerdeEncoded=base64:encode(term_to_binary(Serde)), ResourceGenerationEncoded=base64:encode(term_to_binary(ResourceGeneration)), DirtyVmEncoded=base64:encode(term_to_binary(DirtyVm)), RustlerLoggerEncoded=base64:encode(term_to_binary(RustlerLogger)), io:format(\"PORTED_NIF=~s~nPORTED_NIF_SUBBINARY=~B/~B/~B~nPORTED_NIF_SUBBINARY_THRESHOLDS=~s~nPORTED_NIF_LOAD_LIFECYCLE=~s~nPORTED_NIF_INIT=~s~nPORTED_NIF_LEAF=~s~nPORTED_NIF_SCHEDULER_THREAD=~s~nPORTED_NIF_SERDE=~s~nPORTED_NIF_RESOURCE_GENERATION=~s~nPORTED_NIF_DIRTY_VM=~s~nPORTED_NIF_RUSTLER_LOGGER=~s~n\", [Encoded,Bytes,Referenced,Copied,ThresholdsEncoded,LifecycleEncoded,InitEncoded,LeafEncoded,SchedulerThreadEncoded,SerdeEncoded,ResourceGenerationEncoded,DirtyVmEncoded,RustlerLoggerEncoded]), halt(0).";
    let rustler_value_expected = format!("{expected}\n{stock_subbinary}");
    let rustler_expected = format!(
        "{rustler_value_expected}\n{stock_subbinary_thresholds}\n{stock_lifecycle}\n{stock_init}\n{stock_leaf}\n{stock_scheduler_thread}\n{stock_serde}\n{stock_resource_generation}\n{stock_dirty_vm}\n{stock_rustler_logger}"
    );
    check_source_free_erl_eval(
        &example,
        &rustler_output,
        "ported-nif-rustler",
        rustler_eval,
        &rustler_expected,
        "ported NIF (Rustler through DREAM)",
    )?;

    let rustler_resource_lifecycle_eval = "{ok,_}=application:ensure_all_started(ported_nif), Destructor='Elixir.PortedNif':rustler_resource_destructor_probe(), Stateful='Elixir.PortedNif':rustler_stateful_resource_probe(), DestructorEncoded=base64:encode(term_to_binary(Destructor)), StatefulEncoded=base64:encode(term_to_binary(Stateful)), io:format(\"PORTED_NIF_RESOURCE_DESTRUCTOR=~s~nPORTED_NIF_STATEFUL_RESOURCE=~s~n\", [DestructorEncoded,StatefulEncoded]), halt(0).";
    let stock_resource_lifecycle =
        format!("{stock_resource_destructor}\n{stock_stateful_resource}");
    check_source_free_erl_eval(
        &example,
        &rustler_output,
        "ported-nif-rustler-resource-lifecycle",
        rustler_resource_lifecycle_eval,
        &stock_resource_lifecycle,
        "ported NIF Rustler resource lifecycle",
    )?;

    eprintln!("check-ported-nif: ok");
    Ok(())
}

#[cfg(unix)]
fn assembled_release_artifact(assembled: &std::path::Path) -> Result<std::path::PathBuf, String> {
    let target = assembled.join("target");
    let executable = format!("dreamvm{}", std::env::consts::EXE_SUFFIX);
    let mut candidates = vec![target.join("release").join(&executable)];
    for entry in std::fs::read_dir(&target)
        .map_err(|error| format!("cannot inspect assembled Cargo target: {error}"))?
    {
        let entry =
            entry.map_err(|error| format!("cannot inspect assembled Cargo target: {error}"))?;
        if entry
            .file_type()
            .map_err(|error| format!("cannot inspect {}: {error}", entry.path().display()))?
            .is_dir()
        {
            candidates.push(entry.path().join("release").join(&executable));
        }
    }
    let mut artifacts: Vec<_> = candidates
        .into_iter()
        .filter(|candidate| candidate.is_file())
        .collect();
    artifacts.sort();
    match artifacts.as_slice() {
        [artifact] => Ok(artifact.clone()),
        [] => Err(format!(
            "assembled Cargo target contains no release {executable} artifact"
        )),
        _ => Err(format!(
            "assembled Cargo target contains multiple release {executable} artifacts: {artifacts:?}"
        )),
    }
}

fn prepare_gleam_interop_development_project(
    example: &std::path::Path,
    project: &std::path::Path,
) -> Result<(), String> {
    for directory in ["src", "priv", "home", "cache", "dream-tools"] {
        std::fs::create_dir_all(project.join(directory)).map_err(|error| {
            format!("cannot create Gleam development {directory} directory: {error}")
        })?;
    }
    for file in ["gleam.toml", "manifest.toml"] {
        std::fs::copy(example.join(file), project.join(file))
            .map_err(|error| format!("cannot copy Gleam development file {file}: {error}"))?;
    }
    std::fs::copy(
        example.join("src/gleam_interop_ffi.erl"),
        project.join("src/gleam_interop_ffi.erl"),
    )
    .map_err(|error| format!("cannot copy Gleam development FFI module: {error}"))?;
    Ok(())
}

fn write_gleam_interop_overlay(
    example: &std::path::Path,
    project: &std::path::Path,
    generation: &str,
) -> Result<(), String> {
    let template = std::fs::read_to_string(example.join("src/gleam_interop.gleam"))
        .map_err(|error| format!("cannot read Gleam development source template: {error}"))?;
    const BASELINE: &str = "source-baseline";
    if template.matches(BASELINE).count() != 1 {
        return Err(format!(
            "Gleam development source must contain exactly one {BASELINE:?} marker"
        ));
    }
    std::fs::write(
        project.join("src/gleam_interop.gleam"),
        template.replacen(BASELINE, &format!("source-{generation}"), 1),
    )
    .map_err(|error| format!("cannot write Gleam development source: {error}"))?;
    std::fs::write(
        project.join("priv/overlay-marker.txt"),
        format!("resource-{generation}\n"),
    )
    .map_err(|error| format!("cannot write Gleam development resource: {error}"))
}

fn install_gleam_interop_development_tools(
    binary: &std::path::Path,
    project: &std::path::Path,
) -> Result<(), String> {
    let output = Command::new(binary)
        .current_dir(project)
        .env_clear()
        .env("HOME", project.join("home"))
        .arg("link")
        .arg(project.join("dream-tools"))
        .output()
        .map_err(|error| format!("failed to create Gleam development tool entries: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "creating Gleam development tool entries failed (exit {}):\nstdout:\n{}\nstderr:\n{}",
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(())
}

fn compile_gleam_interop_overlay(
    gleam: &std::path::Path,
    project: &std::path::Path,
) -> Result<(), String> {
    // Gleam is a native build input, but every BEAM tool it starts resolves to
    // the assembled executable. With no other PATH entries, the compiler
    // cannot borrow host erl, erlc, escript, Elixir, or project hook tools.
    let output = Command::new(gleam)
        .current_dir(project)
        .env_clear()
        .env("HOME", project.join("home"))
        .env("PATH", project.join("dream-tools"))
        .env("XDG_CACHE_HOME", project.join("cache"))
        .args(["export", "erlang-shipment"])
        .output()
        .map_err(|error| format!("failed to compile Gleam development overlay: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "Gleam development overlay compilation failed (exit {}):\nstdout:\n{}\nstderr:\n{}",
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(())
}

fn run_gleam_interop_overlay(
    binary: &std::path::Path,
    project: &std::path::Path,
    generation: &str,
) -> Result<(), String> {
    let ebin = project.join("build/erlang-shipment/gleam_interop/ebin");
    let output = Command::new(binary)
        .current_dir(project)
        .env_clear()
        .env("HOME", project.join("home"))
        .env("PATH", project.join("dream-tools"))
        .env("ERL_LIBS", "")
        .arg("erl")
        .arg("-pa")
        .arg(&ebin)
        .args([
            "-noshell",
            "-eval",
            "io:format(\"DREAM_GLEAM_RUST=~p~nDREAM_GLEAM_OVERLAY=~p~n\", [gleam_interop:run(),gleam_interop:development_snapshot()]), halt(0).",
        ])
        .output()
        .map_err(|error| format!("failed to run Gleam development overlay: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "Gleam development overlay failed (exit {}):\nstdout:\n{}\nstderr:\n{}",
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let expected_rust = "DREAM_GLEAM_RUST={40,42}";
    let expected_overlay = format!(
        "DREAM_GLEAM_OVERLAY={{<<\"source-{generation}\">>,<<\"resource-{generation}\\n\">>}}"
    );
    if !stdout.lines().any(|line| line == expected_rust)
        || !stdout.lines().any(|line| line == expected_overlay)
    {
        return Err(format!(
            "Gleam development overlay did not load {expected_rust:?} and {expected_overlay:?}:\n{stdout}"
        ));
    }
    Ok(())
}

fn check_gleam_interop_development_overlay(
    example: &std::path::Path,
    output: &str,
    gleam: &std::path::Path,
) -> Result<(), String> {
    let project = tempfile::tempdir()
        .map_err(|error| format!("cannot create Gleam development project: {error}"))?;
    prepare_gleam_interop_development_project(example, project.path())?;
    let binary = example.join(output);
    install_gleam_interop_development_tools(&binary, project.path())?;

    for generation in ["one", "two"] {
        write_gleam_interop_overlay(example, project.path(), generation)?;
        compile_gleam_interop_overlay(gleam, project.path())?;
        run_gleam_interop_overlay(&binary, project.path(), generation)?;
    }
    Ok(())
}

fn cmd_check_gleam_interop() -> Result<(), String> {
    let metadata = workspace_metadata()?;
    let root = std::path::PathBuf::from(metadata.workspace_root.as_str());
    let example = root.join("examples/gleam-interop");
    check_mixed_example_native_crate(&metadata, &example, "native/counter", "Gleam interop")?;
    let gleam = preflight::pinned_gleam(&root)?;

    let gleam_format = Command::new("mise")
        .current_dir(&example)
        .args(["exec", "--", "gleam", "format", "--check", "src"])
        .status()
        .map_err(|error| format!("failed to check Gleam formatting: {error}"))?;
    if !gleam_format.success() {
        return Err("Gleam formatting check failed".to_owned());
    }

    let dreamvm = build_distribution_cli(&metadata, "Gleam interop")?;
    let output = format!("build/bin/gleam-interop{}", std::env::consts::EXE_SUFFIX);
    let assemble = || {
        Command::new("mise")
            .current_dir(&example)
            .arg("exec")
            .arg("--")
            .arg(&dreamvm)
            .args([
                "build",
                "--manifest",
                "dream.build.toml",
                "--locked",
                "--eject",
                "build/assembled",
                "--output",
                output.as_str(),
            ])
            .status()
            .map_err(|error| format!("failed to assemble Gleam interop example: {error}"))
    };
    let assembly = assemble()?;
    if !assembly.success() {
        return Err(format!(
            "Gleam interop assembly failed (exit {})",
            assembly.code().unwrap_or(-1)
        ));
    }

    // A repeated ejection is the normal edit/build loop. Protect representative
    // Cargo inputs against writes. An ordinary second assembly must verify the
    // source bundle without replacing byte-identical sources or generated
    // files, and Cargo must retain its already-built release executable.
    let assembled = example.join("build/assembled");
    #[cfg(unix)]
    let cargo_artifact = assembled_release_artifact(&assembled)?;
    #[cfg(unix)]
    let cargo_artifact_identity = {
        use std::os::unix::fs::MetadataExt as _;
        let metadata = std::fs::metadata(&cargo_artifact).map_err(|error| {
            format!(
                "cannot inspect assembled Cargo artifact {}: {error}",
                cargo_artifact.display()
            )
        })?;
        (metadata.dev(), metadata.ino())
    };
    let mut unchanged_inputs = vec![
        assembled.join("Cargo.toml"),
        assembled.join("Cargo.lock"),
        assembled.join("src/main.rs"),
        assembled.join(".cargo/config.toml"),
        assembled.join(".dreamvm/runtime/otp.zip"),
        assembled.join(".dreamvm/source/dreamvm/crates/dreamvm-cli/src/lib.rs"),
    ];
    let applications = assembled.join(".dreamvm/applications");
    for entry in std::fs::read_dir(&applications)
        .map_err(|error| format!("cannot inspect generated Gleam applications: {error}"))?
    {
        let entry = entry
            .map_err(|error| format!("cannot inspect generated Gleam application: {error}"))?;
        if entry
            .file_type()
            .map_err(|error| format!("cannot inspect {}: {error}", entry.path().display()))?
            .is_file()
        {
            unchanged_inputs.push(entry.path());
        }
    }
    unchanged_inputs.sort();
    let mut original_permissions = Vec::with_capacity(unchanged_inputs.len());
    for path in &unchanged_inputs {
        let metadata = std::fs::metadata(path).map_err(|error| {
            format!("cannot inspect generated input {}: {error}", path.display())
        })?;
        let permissions = metadata.permissions();
        let mut read_only = permissions.clone();
        read_only.set_readonly(true);
        std::fs::set_permissions(path, read_only).map_err(|error| {
            format!("cannot protect generated input {}: {error}", path.display())
        })?;
        original_permissions.push((path.clone(), permissions));
    }
    let second_assembly = assemble();
    let metadata_preserved = unchanged_inputs.iter().all(|path| {
        std::fs::metadata(path).is_ok_and(|metadata| metadata.permissions().readonly())
    });
    let mut restore_error = None;
    for (path, permissions) in original_permissions {
        if let Err(error) = std::fs::set_permissions(&path, permissions) {
            restore_error = Some(format!(
                "cannot restore generated input permissions for {}: {error}",
                path.display()
            ));
        }
    }
    if let Some(error) = restore_error {
        return Err(error);
    }
    let second_assembly = second_assembly?;
    if !second_assembly.success() {
        return Err(format!(
            "warm Gleam interop assembly failed (exit {})",
            second_assembly.code().unwrap_or(-1)
        ));
    }
    if !metadata_preserved {
        return Err(
            "warm Gleam interop assembly replaced an unchanged generated Cargo input".to_owned(),
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let metadata = std::fs::metadata(&cargo_artifact).map_err(|error| {
            format!(
                "cannot inspect warm Cargo artifact {}: {error}",
                cargo_artifact.display()
            )
        })?;
        if (metadata.dev(), metadata.ino()) != cargo_artifact_identity {
            return Err(format!(
                "warm Gleam interop assembly rebuilt the release Cargo artifact {}",
                cargo_artifact.display()
            ));
        }
    }

    check_source_free_erl_eval(
        &example,
        &output,
        "gleam-interop",
        "Result=gleam_interop:run(), {40,42}=Result, Snapshot=gleam_interop:development_snapshot(), {<<\"source-baseline\">>,<<\"resource-baseline\\n\">>}=Snapshot, io:format(\"GLEAM_RUST=~p~nDREAM_GLEAM_BASELINE=~p~nGLEAM=~p~n\", [Result,Snapshot,os:find_executable(\"gleam\")]), halt(0).",
        "GLEAM_RUST={40,42}\nDREAM_GLEAM_BASELINE={<<\"source-baseline\">>,<<\"resource-baseline\\n\">>}\nGLEAM=false",
        "Gleam",
    )?;

    check_gleam_interop_development_overlay(&example, &output, &gleam)?;

    eprintln!("check-gleam-interop: ok");
    Ok(())
}

/// The DREAM layer map.
///
/// Layer numbers follow `docs/design/architecture.md`. A crate at layer N
/// may depend on workspace crates at layer <= N (same-layer DAGs allowed, no
/// upward dependencies). See ADR 0001.
///
/// Layer 4: foundation: term layout and loader (consume only erly).
/// Layer 5: subsystems that build on foundation crates (atom admission,
/// exceptions, and backend-neutral native-code contracts).
/// Layer 6: IR, processes, GC, and BIF implementations.
/// Layer 7: interpreter, scheduler, VM facade, ETS, code server, and ports.
/// Layer 8: host and protocol adapters.
/// Layer 9: node coordinator (dreamvm-node) + CLI binary (dreamvm-cli).
/// Layer 10: external Rust SDK facade (dreamvm-native).
///
/// ## Layer split: distribution (8) vs node + CLI (9)
///
/// `dreamvm-distribution` is layer 8: it is a pure wire-format /
/// protocol crate with no execution loop. Its direct consumers (layer 7 crates
/// such as `dreamvm-sched` and eventually `dreamvm`) can depend on it without
/// an upward-layer violation.
///
/// `dreamvm-node` is layer 9: it has the coordinator execution loop and
/// depends on `dreamvm-distribution` (layer 8, downward) plus `dreamvm-process`
/// (layer 6, downward). The scheduler can depend on the wire protocol without
/// depending upward on the coordinator, while the coordinator can compose the
/// scheduler-facing drive step without a cycle.
///
/// `dreamvm-cli` is also layer 9 and depends on `dreamvm-node` through an
/// acyclic same-layer edge. Nothing in `dreamvm-node` depends on the CLI.
fn layer_map() -> HashMap<&'static str, u32> {
    let entries: &[(&str, u32)] = &[
        // Layer 4: foundation crates above erly.
        ("dreamvm-term", 4),
        ("dreamvm-loader", 4),
        // Layer 5: subsystems built on dreamvm-term.
        ("dreamvm-atom-table", 5),
        ("dreamvm-bif-traits", 5),
        ("dreamvm-error", 5),
        // Backend-neutral native entry/context vocabulary and deterministic
        // persistent artifact identity. Deps: dreamvm-loader (L4) only among
        // workspace runtime crates. Object emission and invocation stay above.
        ("dreamvm-native-code", 5),
        // v0.7 NIF-2: the typed conversion layer (Decode/Encode since v0.8 B1). Deps:
        // dreamvm-term (L4) + dreamvm-error (L5, same-layer DAG) + erly-symbols.
        // Env-free and process-tier-free: the public NIF-author conversion
        // surface, deliberately BELOW dreamvm-bif-traits so the #[bif] macro may
        // later depend up onto it for argument conversion without a cycle.
        ("dreamvm-nif", 5),
        // v0.8 C2: the native messaging vocabulary (Delivery / classify /
        // ReplyTo / Request / Dest / IntoDest / gen_call wire helper). Deps:
        // dreamvm-term (L4) + dreamvm-nif / dreamvm-bif-traits / dreamvm-error
        // (all L5, same-layer DAG). Sits at L5 because it composes the codec
        // (dreamvm-nif) with the call context (dreamvm-bif-traits) into the
        // messaging surface every service tier (host-runtime, Node, SDK) wraps;
        // the layer map's own comment anticipated upward-onto-nif edges.
        ("dreamvm-messaging", 5),
        // v0.8 D3: the fiber process tier (corosensei-as-trap-future, the
        // Fiber handle, the suspend verbs). Deps today: dreamvm-term (L4) +
        // dreamvm-error (L5, same-layer DAG) + corosensei. Grows same-layer
        // edges onto dreamvm-bif-traits / dreamvm-messaging as the verbs
        // land (the scope doc names the full planned set); host-runtime (L8)
        // wires the ProcessSpec::fiber spawn factory above it.
        ("dreamvm-fiber", 5),
        ("dreamvm-mailbox", 5),
        ("dreamvm-resources", 5),
        // ETF conversion + term_to_binary/binary_to_term codec. Deps:
        // erly-etf (L2), dreamvm-term (L4), dreamvm-atom-table (L5, same-layer
        // DAG). Sits below both consumers: dreamvm-bif-erlang (L6) for the
        // term_to_binary / binary_to_term BIFs, and dreamvm-distribution (L8)
        // which delegates its term_conv to this crate. B.5.
        ("dreamvm-etf", 5),
        // Timer wheel: deps dreamvm-term (L4) + erly-symbols only. Consumed by
        // dreamvm-process (L6), which owns the per-node wheel.
        ("dreamvm-timer", 5),
        // Shared trace primitives. Deps dreamvm-term (L4)
        // + erly-symbols only: the container-independent core (F_TRACE_* flag
        // types, per-MFA match-spec storage + session registries, trace-message
        // timestamp builders). Consumed by dreamvm-bif-erlang (L6), dreamvm-interp
        // (L7), and dreamvm-sched (L7); the VmRegistries-coupled emit helpers +
        // BIF surface stay in dreamvm-bif-erlang. Pinned at L5 by its dep set, so
        // it sits below every trace consumer without a cycle.
        ("dreamvm-trace", 5),
        // Layer 6: IR + BIF surface; v0.2 process model + GC; v0.3 BIF crates.
        ("dreamvm-ir", 6),
        ("dreamvm-bif-erlang", 6),
        ("dreamvm-gc", 6),
        ("dreamvm-process", 6),
        ("dreamvm-bif-lists", 6),
        ("dreamvm-bif-maps", 6),
        ("dreamvm-persistent-term", 6),
        ("dreamvm-bif-crypto", 6),
        ("dreamvm-bif-zstd", 6),
        ("dreamvm-bif-jiffy", 6),
        // v0.5 Phase 1: prim_file:* + erl_prim_loader:read_file/1 BIFs.
        ("dreamvm-bif-file", 6),
        // v0.6 native password-hashing surface (no-C-NIF-ABI strategy).
        // Argon2id + bcrypt + scrypt with PHC/$2b$ output format.
        // Layer 6: pure BIF computation, no async, no I/O beyond OS entropy.
        ("dreamvm-bif-password", 6),
        // v0.6 observability: native-Rust /proc backend for OTP os_mon
        // (cpu_sup/memsup). Layer 6: BIF surface over std::fs /proc reads --
        // no async, no block_on (the same posture OTP takes reading /proc).
        ("dreamvm-bif-os-mon", 6),
        // Layer 7: interpreter + top-level library facade; v0.2 scheduler; v0.3 ETS + code-server + port.
        // Backend-neutral native-statepoint schema and verifier. Deps:
        // dreamvm-ir (L6) only. Cranelift producers sit above it, while the
        // later scheduler-owned runtime capability consumes its verified data.
        ("dreamvm-native-statepoint", 7),
        ("dreamvm-interp", 7),
        ("dreamvm", 7),
        ("dreamvm-sched", 7),
        ("dreamvm-ets", 7),
        ("dreamvm-code-server", 7),
        // ADR 0039: synchronous, safe-Rust, sans-I/O envelope over opaque
        // relocatable IR payloads. Deps: dreamvm-loader (L4), dreamvm-ir (L6),
        // and erly-symbols. Source selection and code admission stay in the
        // acyclic same-layer code-server consumer added by a later slice.
        ("dreamvm-boot-image", 7),
        ("dreamvm-port", 7),
        // Layer 8: distribution wire-format crate; v0.4 JIT + pg.
        // dreamvm-distribution is pure protocol; no execution loop.
        // Layer-7 crates can depend on it without upward violations.
        ("dreamvm-distribution", 8),
        ("dreamvm-jit-cranelift", 8),
        ("dreamvm-bif-pg", 8),
        // Public application packer shared by Rust build scripts and the CLI.
        // It depends on code-server validation (7) and feeds composition (9).
        ("dreamvm-build", 8),
        // Layer 9: node coordinator + CLI binary.
        // dreamvm-node depends on lower layers; dreamvm-cli depends on it through
        // an acyclic same-layer edge.
        ("dreamvm-node", 9),
        ("dreamvm-cli", 9),
        // v0.4 new crates (W0 stub burst).
        // Layer 6: pure BIF crates + type adapter.
        ("dreamvm-types", 6),
        ("dreamvm-bif-asn1", 6),
        ("dreamvm-bif-inet", 6),
        // Layer 7: BIF crates that compose layer-6 BIFs.
        ("dreamvm-rust-process", 7),
        ("dreamvm-bif-ssl", 7),
        // v0.6 ADR 0015 C1: the push-only NodeSubstrate impl (DreamSubstrateTx)
        // + the HostOp wire enum. Cargo deps top out at dreamvm-process (6)
        // downward (PidGenerator for local_pid) plus dreamvm-etf (5) /
        // dreamvm-atom-table (5) for the reply term conversion. It does NOT
        // name dreamvm-sched: the scheduler DRAINS its HostOp channel (the
        // consumer-side edge, exactly as dreamvm-host-runtime avoids a
        // dreamvm-sched edge by exposing a receiver the scheduler holds).
        // Pinned at 7 by PLACEMENT alongside dreamvm-rust-process: it is the
        // process-substrate adapter, consumed by the scheduler drain (7, C2)
        // and the host supervision (8, C3).
        ("dreamvm-node-substrate", 7),
        // v0.5 new crates (W0 stub burst; not workspace members until W0).
        // Layer 7: boot/config/logging atop the runtime + process/scheduler tier.
        // config + env BIFs and the logging backend all depend downward on
        // layer-6/7 crates and are consumed by the CLI (9). ADR 0012:
        // dreamvm-application removed from main (preserved on rust-ac branch).
        ("dreamvm-config", 7),
        ("dreamvm-logging", 7),
        // Layer 8: pg host adapter. Depends downward on dreamvm-rust-process /
        // dreamvm-sched (7) + erly-pg-host-core; consumed same-layer by
        // dreamvm-bif-pg (8). Layer 9 would force bif-pg(8) to depend upward.
        ("dreamvm-host-runtime", 8),
        // Layer 9: cross-node hot reload 2PC coordinator (v0.5 D2). A pure
        // sans-io state machine with ZERO dreamvm-node dependency: its Cargo
        // deps top out at dreamvm-code-server (7) + dreamvm-loader (4) downward.
        // Pinned at L9 by PLACEMENT, not by a dependency edge: it is the
        // protocol brain for the future G1 cluster-server driver that WILL own
        // dreamvm-node's gossip transport + nodedown signal. No same-layer edge
        // to dreamvm-node today.
        ("dreamvm-code-server-cluster", 9),
        // Layer 10: the SDK assembly crate (v0.8 C3b). A new TOP assembly layer.
        // dreamvm-native is PURE re-export: it depends UP-the-stack on
        // dreamvm-host-runtime (8) + dreamvm-sched (7) plus the L5 author
        // surfaces (dreamvm-nif / dreamvm-messaging / dreamvm-bif-traits) and
        // external erly cores, and NOTHING depends on it. Pinned above every
        // runtime crate so the one-dependency author surface can name any of
        // them without a same-layer cycle; nothing sits above it.
        ("dreamvm-native", 10),
        // Rust LiveView surface (v0.8). Modelled on a third-party library
        // crate: it consumes ONLY the dreamvm-native facade (plus its own
        // proc-macro crate, layer-exempt), exactly like an out-of-tree
        // native crate would, so the whole surface stays copyable. Same
        // layer as dreamvm-native with an acyclic same-layer edge
        // (liveview -> native; nothing depends back).
        ("dreamvm-liveview", 10),
    ];
    entries.iter().copied().collect()
}

/// Crates exempt from layer enforcement (examples / build-time / test-only / proc-macro).
///
/// `xtask` is the build-time runner; `dreamvm-test-harness`,
/// `dreamvm-test-fixtures`, `dreamvm-test-toolchain`, `dreamvm-test-epmd`, and
/// `dreamvm-test` (the public
/// out-of-tree embedded-VM facade) are test infrastructure consumed only as
/// [dev-dependencies] of the runtime crates (or, for the facade, out-of-tree);
/// `dreamvm-bif-macro` / `dreamvm-test-macro` are proc-macro crates
/// (compile-time tooling); and
/// `dreamvm-acceptance` drives the shipped `dreamvm-cli` binary as OS processes
/// over real sockets. Tokenboard's application packages are workspace members
/// for test ownership but consume the public SDK as examples. All sit outside
/// the runtime layer graph per ADR 0001.
///
/// Single source of truth so `cmd_check_layers`, the same-layer-DAG check, and
/// the coverage test agree on the exempt set.
fn layer_excluded_crates() -> HashSet<&'static str> {
    [
        "xtask",
        "dreamvm-test-harness",
        "dreamvm-test-fixtures",
        "dreamvm-test-toolchain",
        "dreamvm-test-epmd",
        "dreamvm-test",
        "dreamvm-test-macro",
        "dreamvm-bif-macro",
        "dreamvm-nif-derive",
        "dreamvm-liveview-macro",
        "dreamvm-acceptance",
        "dreamvm-tokenboard",
        "dreamvm-tokenboard-liveview",
        // Rustler compatibility shim + its macro crate: compile-time compat
        // tooling that lowers to `#[bif]`, outside the runtime layer graph.
        // The facade's package name is `rustler` (required for the Cargo
        // `[patch]` swap); the directory is `crates/dreamvm-rustler-shim`.
        "rustler",
        "dreamvm-rustler-macros",
    ]
    .iter()
    .copied()
    .collect()
}

/// Detect upward layer violations in a workspace dependency graph.
///
/// Pure logic, decoupled from `cargo_metadata` so it can be exercised with a
/// planted graph. `deps_by_crate` maps each in-workspace crate to its
/// runtime (non-dev/non-build) workspace dependency names. Returns one error
/// string per problem: a crate missing from the layer map, a dependency
/// missing from the layer map, or a dependency that sits at a higher layer
/// than its dependent (the upward violation ADR 0001 forbids).
fn check_upward_violations(
    layers: &HashMap<&str, u32>,
    excluded: &HashSet<&str>,
    workspace_names: &HashSet<String>,
    deps_by_crate: &[(String, Vec<String>)],
) -> Vec<String> {
    let mut errors: Vec<String> = Vec::new();

    for (name, deps) in deps_by_crate {
        let name = name.as_str();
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

        for dep_name in deps {
            let dep_name = dep_name.as_str();
            // We only enforce against workspace crates. External deps
            // are always allowed.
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

    errors
}

fn cmd_check_layers() -> Result<(), String> {
    let metadata = MetadataCommand::new()
        .exec()
        .map_err(|e| format!("cargo metadata failed: {e}"))?;

    let layers = layer_map();
    let excluded = layer_excluded_crates();

    let workspace_names: HashSet<String> = metadata
        .workspace_packages()
        .iter()
        .map(|p| p.name.to_string())
        .collect();

    // Collect each crate's runtime (non-dev/non-build) workspace dependencies,
    // then run the pure violation check.
    let deps_by_crate: Vec<(String, Vec<String>)> = metadata
        .workspace_packages()
        .iter()
        .map(|package| {
            let deps = package
                .dependencies
                .iter()
                .filter(|dep| {
                    // Dev-dependencies and build-dependencies are exempt: they
                    // do not enter the published runtime dep graph. See ADR 0001.
                    dep.kind != DependencyKind::Development && dep.kind != DependencyKind::Build
                })
                .map(|dep| dep.name.to_string())
                .collect();
            (package.name.to_string(), deps)
        })
        .collect();

    let mut errors = check_upward_violations(&layers, &excluded, &workspace_names, &deps_by_crate);

    // ------------------------------------------------------------------
    // Same-layer DAG acyclicity check (post-mortem #8).
    //
    // ADR 0001 permits same-layer edges (crates at the same layer can
    // depend on each other), but that permission only applies to DAGs.
    // A cycle between same-layer crates would mean neither can be built
    // before the other; cargo would fail, but `check-layers` would
    // silently pass without this second check.
    //
    // Algorithm: Kahn's topological sort on the subgraph of same-layer
    // edges. If the sort consumes all nodes, the subgraph is a DAG; if
    // any nodes remain (they are part of a cycle), emit an error.
    // ------------------------------------------------------------------
    if let Err(cycle_err) = check_same_layer_dag(&metadata, &layers, &excluded) {
        errors.push(cycle_err);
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

/// Check that same-layer edges form a DAG (no cycles).
///
/// Builds a directed graph of edges (A -> B) where layer(A) == layer(B) and
/// A depends on B. Runs Kahn's algorithm to detect cycles.
///
/// Returns `Ok(())` if the same-layer subgraph is acyclic, or `Err(msg)`
/// describing the cycle.
///
/// Post-mortem #8: "No `cargo xtask check-layers` enforcement of same-layer
/// DAG acyclicity."
fn check_same_layer_dag(
    metadata: &cargo_metadata::Metadata,
    layers: &HashMap<&str, u32>,
    excluded: &HashSet<&str>,
) -> Result<(), String> {
    // Build the same-layer adjacency lists.
    // `adj[a]` = set of packages that `a` depends on at the same layer.
    let mut adj: HashMap<String, HashSet<String>> = HashMap::new();
    let mut in_degree: HashMap<String, usize> = HashMap::new();

    // Initialise every in-scope package with in_degree 0.
    for package in metadata.workspace_packages() {
        let name = package.name.as_str();
        if excluded.contains(name) || !layers.contains_key(name) {
            continue;
        }
        adj.entry(name.to_string()).or_default();
        in_degree.entry(name.to_string()).or_insert(0);
    }

    let workspace_names: HashSet<String> = metadata
        .workspace_packages()
        .iter()
        .map(|p| p.name.to_string())
        .collect();

    for package in metadata.workspace_packages() {
        let name = package.name.as_str();
        if excluded.contains(name) || !layers.contains_key(name) {
            continue;
        }
        let pkg_layer = layers[name];

        for dep in &package.dependencies {
            if dep.kind == cargo_metadata::DependencyKind::Development
                || dep.kind == cargo_metadata::DependencyKind::Build
            {
                continue;
            }
            let dep_name = dep.name.as_str();
            if !workspace_names.contains(dep_name)
                || excluded.contains(dep_name)
                || !layers.contains_key(dep_name)
            {
                continue;
            }
            let dep_layer = layers[dep_name];
            if dep_layer == pkg_layer {
                // Same-layer edge: `name` depends on `dep_name`.
                adj.entry(name.to_string())
                    .or_default()
                    .insert(dep_name.to_string());
                *in_degree.entry(dep_name.to_string()).or_insert(0) += 1;
            }
        }
    }

    // Kahn's algorithm: process nodes with in_degree == 0.
    let mut queue: std::collections::VecDeque<String> = in_degree
        .iter()
        .filter(|(_, d)| **d == 0)
        .map(|(n, _)| n.clone())
        .collect();
    let mut processed = 0usize;
    let total = in_degree.len();

    while let Some(node) = queue.pop_front() {
        processed += 1;
        for neighbor in adj.get(&node).cloned().unwrap_or_default() {
            let deg = in_degree.entry(neighbor.clone()).or_insert(0);
            if *deg > 0 {
                *deg -= 1;
                if *deg == 0 {
                    queue.push_back(neighbor);
                }
            }
        }
    }

    if processed == total {
        Ok(())
    } else {
        // Nodes remaining in in_degree with degree > 0 are part of a cycle.
        let cycle_nodes: Vec<String> = in_degree
            .into_iter()
            .filter(|(_, d)| *d > 0)
            .map(|(n, _)| n)
            .collect();
        let mut sorted_nodes = cycle_nodes;
        sorted_nodes.sort();
        Err(format!(
            "same-layer cycle detected among: {}. \
             Same-layer edges must form a DAG (ADR 0001).",
            sorted_nodes.join(", ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The whole point of the change: a red stage no longer hides the stages
    /// after it, and the summary names every one of them.
    #[test]
    fn a_failing_stage_does_not_hide_the_stages_after_it() {
        let mut sweep = Sweep::default();
        sweep.record("first", Ok(()));
        sweep.record("second", Err("stage `second` failed (exit 101)".to_owned()));
        sweep.record("third", Ok(()));
        sweep.record("fourth", Err("stage `fourth` failed (exit 1)".to_owned()));

        let reported = sweep
            .finish(Instant::now())
            .expect_err("a sweep with failures must fail");
        assert!(reported.contains("2 of 4 stages FAILED"), "{reported}");
        assert!(reported.contains("second"), "{reported}");
        assert!(
            reported.contains("fourth"),
            "the stage AFTER the first failure is the one that used to be \
             invisible: {reported}"
        );
    }

    /// A tier's line has to say how much of it failed. Without a `?` to stop
    /// the run, an all-green tier and an all-red one print the same thing if
    /// the line carries only elapsed time.
    #[test]
    fn a_tier_reports_its_own_failures_and_not_the_whole_sweeps() {
        let mut sweep = Sweep::default();
        sweep.record("earlier tier", Err("failed".to_owned()));

        let mark = sweep.mark();
        assert_eq!(mark.run, 1);
        assert_eq!(mark.failed, 1);

        sweep.record("in tier", Ok(()));
        sweep.record("in tier too", Err("failed".to_owned()));
        assert_eq!(sweep.run - mark.run, 2);
        assert_eq!(sweep.failures.len() - mark.failed, 1);
    }

    /// An abort is a reason to stop running, not a reason to discard what the
    /// run already found.
    #[test]
    fn an_abort_still_names_what_had_already_failed() {
        let mut sweep = Sweep::default();
        sweep.record("check-doc-links", Err("two dead links".to_owned()));

        let reported = sweep.abort("stage `build` failed (exit 101)");
        assert!(reported.contains("check-doc-links"), "{reported}");
        assert!(reported.contains("build"), "{reported}");
    }

    #[cfg(unix)]
    #[test]
    fn bounded_command_captures_completed_output() {
        let mut command = Command::new("sh");
        command.args(["-c", "printf stdout; printf stderr >&2"]);

        let output = run_command_bounded(&mut command, std::time::Duration::from_secs(1))
            .expect("short child must finish before the deadline");

        assert!(output.status.success());
        assert_eq!(output.stdout, b"stdout");
        assert_eq!(output.stderr, b"stderr");
    }

    #[cfg(unix)]
    #[test]
    fn bounded_command_kills_reaps_and_captures_timed_out_output() {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "printf stdout; printf stderr >&2; while :; do :; done",
        ]);

        match run_command_bounded(&mut command, std::time::Duration::from_millis(25)) {
            Err(BoundedCommandError::TimedOut { stdout, stderr, .. }) => {
                assert_eq!(stdout, b"stdout");
                assert_eq!(stderr, b"stderr");
            }
            result => panic!("busy child must time out with captured output: {result:?}"),
        }
    }

    /// Verify the workspace has no same-layer cycles.
    ///
    /// This test runs `cargo metadata` and checks the actual workspace. It
    /// documents the post-mortem #8 requirement and will fail loudly if a
    /// cycle is introduced.
    #[test]
    fn workspace_same_layer_edges_are_acyclic() {
        let metadata = cargo_metadata::MetadataCommand::new()
            .exec()
            .expect("cargo metadata must succeed in the workspace");
        let layers = layer_map();
        let excluded = layer_excluded_crates();

        let result = check_same_layer_dag(&metadata, &layers, &excluded);
        assert!(
            result.is_ok(),
            "same-layer cycle detected in workspace: {:?}",
            result.err()
        );
    }

    /// Every workspace crate must appear in `layer_map` (or be on the exempt
    /// list). The layer map is the authoritative layer assignment for the whole
    /// workspace; a crate missing from it makes `check-layers` emit a "not in
    /// the layer map" error. This test catches a freshly-added crate that was
    /// never given a layer: before it ever reaches the `just gate` run.
    #[test]
    fn every_workspace_crate_is_in_layer_map_or_excluded() {
        let metadata = cargo_metadata::MetadataCommand::new()
            .exec()
            .expect("cargo metadata must succeed in the workspace");
        let layers = layer_map();
        let excluded = layer_excluded_crates();

        let missing: Vec<String> = metadata
            .workspace_packages()
            .iter()
            .map(|p| p.name.to_string())
            .filter(|name| !excluded.contains(name.as_str()) && !layers.contains_key(name.as_str()))
            .collect();

        assert!(
            missing.is_empty(),
            "workspace crate(s) absent from layer_map (and not excluded): {missing:?}. \
             Add each to `layer_map` in crates/xtask/src/main.rs or to \
             `layer_excluded_crates` if it is build/test-only."
        );
    }

    /// `check_upward_violations` must flag a planted upward edge: a low-layer
    /// crate depending on a higher-layer crate. This is the exact violation
    /// ADR 0001 forbids and the gate exists to catch.
    #[test]
    fn check_upward_violations_flags_planted_upward_edge() {
        let layers: HashMap<&str, u32> =
            [("low-crate", 4), ("high-crate", 7)].into_iter().collect();
        let excluded: HashSet<&str> = HashSet::new();
        let workspace_names: HashSet<String> = ["low-crate", "high-crate"]
            .iter()
            .map(|s| s.to_string())
            .collect();

        // low-crate (layer 4) depends on high-crate (layer 7): upward violation.
        let deps_by_crate = vec![
            ("low-crate".to_string(), vec!["high-crate".to_string()]),
            ("high-crate".to_string(), vec![]),
        ];

        let errors = check_upward_violations(&layers, &excluded, &workspace_names, &deps_by_crate);
        assert_eq!(
            errors.len(),
            1,
            "expected exactly one violation: {errors:?}"
        );
        assert!(
            errors[0].contains("upward layer violation")
                && errors[0].contains("low-crate")
                && errors[0].contains("high-crate"),
            "violation message must name the offending edge: {errors:?}"
        );
    }

    /// The mirror case: a downward edge (high layer -> low layer) is allowed
    /// and produces no violation. Guards against a sign-flip regression in the
    /// comparison that would make the gate reject every legal dependency.
    #[test]
    fn check_upward_violations_allows_downward_edge() {
        let layers: HashMap<&str, u32> =
            [("low-crate", 4), ("high-crate", 7)].into_iter().collect();
        let excluded: HashSet<&str> = HashSet::new();
        let workspace_names: HashSet<String> = ["low-crate", "high-crate"]
            .iter()
            .map(|s| s.to_string())
            .collect();

        // high-crate (7) depends on low-crate (4): cleanly downward, no error.
        let deps_by_crate = vec![
            ("high-crate".to_string(), vec!["low-crate".to_string()]),
            ("low-crate".to_string(), vec![]),
        ];

        let errors = check_upward_violations(&layers, &excluded, &workspace_names, &deps_by_crate);
        assert!(
            errors.is_empty(),
            "downward dependency must not produce a violation: {errors:?}"
        );
    }
}
