//! DREAM workspace maintenance commands.
//!
//! Subcommands:
//! - `preflight`         : run the full local CI sweep: fmt, build, clippy,
//!   strict release-prerequisite validation, the pinned launcher differential,
//!   the `--cfg acceptance` clippy pass over `dreamvm-acceptance` (the
//!   cfg-gated harnesses the default clippy never compiles), test, and the full
//!   `just gate` integrity set (check-layers, check-bif-duplicates,
//!   check-compat-matrix, check-doc-style, surface-inventory,
//!   fixture/oracle checks, external Rust consumers, and native SDK lints).
//! - `check-preflight-prerequisites`: run only the strict, read-only
//!   environment check (pinned tools, offline Hex fixtures, nextest, PTY
//!   support) that `preflight` applies after preparing dependencies. Useful
//!   after setting up or changing a machine.
//! - `check-sdk-consumer`: compile the standalone projects that exercise
//!   `dreamvm` with no direct dependencies on implementation crates.
//! - `check-rustler-oracle`: validate the Rustler NIF oracle on stock BEAM.
//! - `check-layers`      : enforce the layered-architecture rule (ADR 0001).
//! - `gen-fixtures`      : recompile `.beam` fixtures from sources under
//!   `crates/dreamvm-test-support/sources/` via the mise-pinned OTP toolchain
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
//! - `gen-process-oracle`: FULL regenerator: drive each entry's `otp_expr`
//!   through the pinned OTP and rewrite the committed process-lifecycle oracle
//!   from OTP's actual output.
//! - `gen-gc-oracle`     : FULL regenerator for the gc_stress oracle: drive
//!   each of the 4 entries' `otp_expr` (inlined gc_stress recurrence) through
//!   the pinned OTP and rewrite the committed gc_stress_oracle.toml. The
//!   `gen-all-oracles` sweep runs the gc_stress regenerator in verify-only
//!   mode (ADR 0008).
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
//!   dreamvm-bif-stdlib asn1 oracle by driving OTP's asn1rt_nif NIF
//!   (encode_per_complete/1, decode_ber_tlv/1, encode_ber_tlv/1). The
//!   provenance carries the command.
//! - `gen-application-oracle`: PARTIAL regenerator for the committed
//!   application oracle (in dreamvm/tests/oracles): authors the deterministic
//!   app-not-loaded / set_env round-trip subset from the pinned OTP; curates the
//!   state-dependent rest (which_applications, version strings, ENOENT errors).
//!   The gen-all-oracles sweep runs it in verify-only mode (ADR 0008).
//! - `gen-logger-oracle` : spot-check the committed dreamvm-host-runtime level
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
//! - `gen-trace-oracle`  : the systematized ADR-0008 trace differential
//!   (observability O7). Runs a curated set of trace scenarios (call / return /
//!   message / procs / timestamp variants / dbg-smoke) under the pinned OTP via
//!   an embedded escript, captures the exact tracer-message sequence, normalizes
//!   it (pids/refs -> `$pid`/`$ref`; the `{trace_ts,...}` timestamp element ->
//!   `$ts_now`/`$ts_mono`/`$ts_strict` shape placeholders), and verifies the
//!   committed oracle (`crates/dreamvm-core-jit/tests/oracles/trace_oracle.toml`)
//!   matches the live OTP. `--write` regenerates the oracle from the live
//!   capture (audited regeneration). The DREAM half of the differential replays
//!   the same scenarios and asserts against this oracle in
//!   `dreamvm-core-jit/tests/trace_oracle_otp29.rs`.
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
//! - `verify-fixtures-deep [STEM ...]`: recompile Erlang fixtures through the
//!   pinned pipeline and byte-compare them with the committed `.beam` files.
//!   Read-only and intentionally opt-in because a full run starts hundreds of
//!   compiler processes.
//! - `verify-otp-fixtures`: byte-compare each committed `otp/<mod>.beam`
//!   against the pinned OTP install's copy (OTP-pin drift check).
//! - `check-fixture-provenance`: for every `.beam` in the fixture directories,
//!   assert a provenance entry exists and the `.erl` source SHA-256 matches the
//!   recorded hash. Wired into `just gate`.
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
//! - `check-compat-matrix`: cross-check `docs/reference/beam-compat-matrix.md` against
//!   the BIF inventory (module names of the form `[a-z_][a-z0-9_]*`). Reports
//!   malformed, repeated and unrecognized-status matrix rows, missing matrix
//!   rows (module has BIFs but no entry), stale rows (matrix claims native BIFs but none are registered),
//!   and status mismatches (matrix says `auto-loaded`/`unimplemented` but
//!   native BIFs exist). Wired into `just gate`.
//! - `check-doc-links`: every `docs/**.md` path named in tracked or newly added
//!   source must exist. Catches a documentation move or deletion that left a code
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
//! - `check-examples`: static shape check for the numbered `examples/NN-name/`
//!   projects: contiguous numbering, a `dreamvm.toml`, a link from
//!   `examples/README.md`, the five README sections, tracked File Map paths,
//!   and README walkthrough steps that match the code's `Step N:` comments.
//!   Wired into `just gate`.
//! - `surface-inventory [--write]`: renders
//!   `docs/reference/rust-sdk/surface-inventory.md` from the shipped surface (the
//!   `#[bif]` attributes + their `stability:` tags and `dreamvm`'s
//!   re-export tree) and, without
//!   `--write`, fails if the committed page has drifted or if any first-party
//!   verb / SDK module ships untiered.
//! - `check-test-deadlines`: reject a test whose own wall-clock budget sums
//!   past the `cargo nextest` cap that applies to it, which makes the cap's
//!   `SIGKILL` win and the test's own diagnostic unreachable. Wired into
//!   `just gate`.
//! - `check-toolchain-resolution`: reject bare-name BEAM engine spawns,
//!   which can silently resolve to DREAM's own compatibility entries. Wired
//!   into `just gate`.
//! - `prune-worktrees`     : remove stale `.claude/worktrees/agent-*`
//!   worktrees, their branches, and the on-disk Cargo target each one
//!   configures. Default strategy: every branch commit reachable from `main`.
//!   Optional TTL mode via `--ttl-days N`. Locked worktrees and worktrees with
//!   uncommitted or untracked content are always kept. Run with `--dry-run`
//!   first.
//! - `install`             : produce the OTP-compatible DREAM install tree
//!   under `~/.local/share/dream/<vsn>/` (`bin/dreamvm`, DREAM compatibility
//!   links, an external-EPMD shim, erts links, and OTP_VERSION). Requires a
//!   prior `cargo build --release -p dreamvm-cli`. Options: `--prefix <DIR>`
//!   (default `~/.local/share/dream`) and `--vsn <VERSION>` (default from
//!   workspace `Cargo.toml`). See `scripts/epmd_shim.sh` and
//!   `docs/guides/install.md` for the OTP-style release-tree workflow.

use std::process::{self, Command};
use std::time::Instant;

use cargo_metadata::MetadataCommand;

mod bif_gap_sweep;
mod bounded;
mod check_bif_duplicates;
mod check_compat_matrix;
mod check_determinism_hygiene;
mod check_doc_links;
mod check_doc_style;
mod check_examples;
mod check_layers;
mod check_parity_hygiene;
mod check_profiles;
mod check_rustler_oracle;
mod check_sdk_consumer;
mod check_test_deadlines;
mod check_toolchain_resolution;
mod companion_beams;
mod corpus;
mod ecosystem;
mod fixtures;
mod gen_utf8_compose;
mod install;
mod mfa_set;
mod normalize_fixture_paths;
mod oracle;
mod otp_matrix;
mod preflight;
mod prune_worktrees;
mod reaper;
mod regen_canonical;
mod surface_inventory;
mod types_stdlib;
mod upstream_corpus;
mod version_stamps;
mod workspace;

use bounded::{BoundedCommandError, run_command_bounded};
use check_layers::cmd_check_layers;
use check_rustler_oracle::cmd_check_rustler_oracle;
use check_sdk_consumer::cmd_check_sdk_consumer;

pub(crate) fn main() {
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
        Some("check-rustler-oracle") => {
            let remaining = args.collect::<Vec<_>>();
            exit_on_err(cmd_check_rustler_oracle(&remaining))
        }
        Some("check-layers") => exit_on_err(cmd_check_layers()),
        Some("check-profiles") => exit_on_err(check_profiles::cmd_check_profiles()),
        Some("gen-fixtures") => {
            let force = args.any(|a| a == "--force");
            exit_on_err(fixtures::cmd_gen_fixtures(force))
        }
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
        Some("gen-gc-oracle") => exit_on_err(oracle::gen_gc_oracle()),
        Some("gen-lists-oracle") => exit_on_err(oracle::gen_lists_oracle()),
        Some("gen-maps-oracle") => exit_on_err(oracle::gen_maps_oracle()),
        Some("gen-persistent-term-oracle") => exit_on_err(oracle::gen_persistent_term_oracle()),
        Some("gen-code-server-oracle") => exit_on_err(oracle::gen_code_server_oracle()),
        Some("gen-ets-oracle") => exit_on_err(oracle::gen_ets_oracle()),
        Some("gen-crypto-oracle") => exit_on_err(oracle::gen_crypto_oracle()),
        Some("gen-asn1-oracle") => exit_on_err(oracle::gen_asn1_oracle()),
        Some("gen-application-oracle") => exit_on_err(oracle::gen_application_oracle()),
        Some("gen-logger-oracle") => exit_on_err(oracle::gen_logger_oracle()),
        Some("gen-distribution-oracle") => exit_on_err(oracle::gen_distribution_oracle()),
        Some("gen-trace-oracle") => {
            let remaining: Vec<String> = args.collect();
            exit_on_err(oracle::gen_trace_oracle(&remaining))
        }
        Some("check-trace-oracle") => exit_on_err(oracle::check_trace_oracle()),
        Some("gen-zlib-oracle") => exit_on_err(oracle::gen_zlib_oracle()),
        Some("gen-zstd-oracle") => exit_on_err(oracle::gen_zstd_oracle()),
        Some("gen-jiffy-oracle") => exit_on_err(oracle::gen_jiffy_oracle()),
        Some("gen-all-oracles") => exit_on_err(oracle::gen_all_oracles()),
        Some("gen-types-stdlib") => exit_on_err(types_stdlib::gen_types_stdlib()),
        Some("check-types-stdlib") => exit_on_err(types_stdlib::check_types_stdlib()),
        Some("check-types-stdlib-coverage") => {
            exit_on_err(types_stdlib::check_types_stdlib_coverage())
        }
        Some("gen-utf8-compose") => {
            let remaining: Vec<String> = args.collect();
            exit_on_err(gen_utf8_compose::gen_utf8_compose(&remaining))
        }
        Some("gen-companion-beams") => exit_on_err(companion_beams::gen_companion_beams()),
        Some("check-companion-beams") => exit_on_err(companion_beams::check_companion_beams()),
        Some("test-companion-beams") => exit_on_err(companion_beams::test_companion_beams()),
        Some("check-gleam-cache-oracle") => exit_on_err(cmd_check_gleam_cache_oracle()),
        Some("regen-canonical") => exit_on_err(regen_canonical::regen()),
        Some("bif-gap-sweep") => exit_on_err(bif_gap_sweep::cmd_bif_gap_sweep()),
        Some("check-bif-duplicates") => {
            exit_on_err(check_bif_duplicates::cmd_check_bif_duplicates())
        }
        Some("check-compat-matrix") => exit_on_err(check_compat_matrix::cmd_check_compat_matrix()),
        Some("check-doc-links") => exit_on_err(check_doc_links::cmd_check_doc_links()),
        Some("check-doc-style") => exit_on_err(check_doc_style::cmd_check_doc_style()),
        Some("check-examples") => exit_on_err(check_examples::cmd_check_examples()),
        Some("check-parity-hygiene") => {
            let write = args.any(|a| a == "--write-baseline");
            exit_on_err(check_parity_hygiene::cmd_check_parity_hygiene(write))
        }
        Some("check-test-deadlines") => {
            exit_on_err(check_test_deadlines::cmd_check_test_deadlines())
        }
        Some("check-toolchain-resolution") => {
            exit_on_err(check_toolchain_resolution::cmd_check_toolchain_resolution())
        }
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
        Some("check-determinism-hygiene") => {
            exit_on_err(check_determinism_hygiene::cmd_check_determinism_hygiene())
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

fn cmd_check_gleam_cache_oracle() -> Result<(), String> {
    let root = workspace::workspace_root()?;
    let manifest = root.join("tests/external-consumers/gleam-cache-oracle/Cargo.toml");
    let isolated_target = target_dir(&root).join("gleam-cache-oracle");
    let status = Command::new("cargo")
        .current_dir(&root)
        .env("CARGO_TARGET_DIR", &isolated_target)
        .args([
            "test",
            "--frozen",
            "--manifest-path",
            manifest
                .to_str()
                .ok_or("non-UTF-8 gleam-cache-oracle manifest path")?,
        ])
        .status()
        .map_err(|e| format!("failed to spawn cargo test for gleam-cache-oracle: {e}"))?;
    if !status.success() {
        return Err(format!(
            "gleam-cache-oracle failed (exit {})",
            status.code().unwrap_or(-1)
        ));
    }
    Ok(())
}

pub(crate) fn usage() {
    eprintln!("usage: cargo xtask <subcommand>");
    eprintln!();
    eprintln!("subcommands:");
    eprintln!("  preflight         run the full local CI sweep");
    eprintln!(
        "  check-preflight-prerequisites verify pinned tools, offline Hex fixtures, nextest, and PTY support"
    );
    eprintln!("  check-sdk-consumer compile and run external Rust SDK consumers");
    eprintln!("  check-gleam-cache-oracle run the isolated gleam-core .cache differential suite");
    eprintln!("  gen-types-stdlib   regenerate erly-types-stdlib from pinned OTP Dbgi specs");
    eprintln!("  check-types-stdlib verify erly-types-stdlib matches pinned OTP Dbgi specs");
    eprintln!("  check-types-stdlib-coverage verify erly-types-stdlib module coverage");
    eprintln!(
        "  gen-utf8-compose <otp-src> regenerate the filename composition table from OTP source"
    );
    eprintln!("  gen-companion-beams compile erly_companion.erl across supported OTP majors");
    eprintln!("  check-companion-beams verify committed erly_companion .beam matrix");
    eprintln!("  test-companion-beams run EUnit tests on erly_companion.erl");
    eprintln!(
        "  check-rustler-oracle [--dream-executable PATH] compare Rustler probes with stock BEAM"
    );
    eprintln!("  check-layers      enforce the layered-architecture rule");
    eprintln!(
        "  check-profiles    enforce Apache-2.0 licensing, publishability, and 4-profile closure"
    );
    eprintln!(
        "  check-version-stamps  every committed oracle/provenance otp_version stamp matches the \
         mise.toml pin"
    );
    eprintln!(
        "  regen-canonical   regenerate every fixture and oracle against the pinned toolchain, \
         then check the version stamps"
    );
    eprintln!("  gen-fixtures      recompile .beam fixtures via the mise-pinned OTP");
    eprintln!("  gen-bif-oracle     regenerate the BIF oracle from pinned OTP (full)");
    eprintln!("  gen-counters-oracle regenerate the counters:* oracle from pinned OTP (full)");
    eprintln!("  gen-interp-oracle  regenerate the interp oracle from pinned OTP (full)");
    eprintln!("  gen-loader-oracle  regenerate the loader projection from pinned OTP (full)");
    eprintln!(
        "  gen-process-oracle regenerate the process-lifecycle oracle from pinned OTP (full)"
    );
    eprintln!("  gen-gc-oracle      regenerate gc_stress oracle from pinned OTP");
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
    eprintln!("  gen-asn1-oracle    regenerate the dreamvm-bif-stdlib asn1 oracle from pinned OTP");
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
    eprintln!(
        "  bif-gap-sweep         call every native function OTP's own modules import on the pinned \
         OTP and on dreamvm; fails if one exists on OTP and not on dreamvm"
    );
    eprintln!(
        "  check-bif-duplicates  detect duplicate (module, name, arity) BIF registrations \
         in the inventory and source declarations; fast-fail gate"
    );
    eprintln!(
        "  check-test-deadlines  reject a test budget that its nextest cap can never let fire"
    );
    eprintln!(
        "  check-toolchain-resolution reject bare-name engine spawns that can resolve to DREAM"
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
         docs/reference/conformance/ and delete generated pages whose corpus has no \
         baselines; with a corpus name, only that one page"
    );
    eprintln!("  corpus-coverage [--check]  every corpus suite has a committed baseline");
    eprintln!(
        "  check-corpus-classification  validate divergence and incomplete-run classifications"
    );
    eprintln!(
        "  corpus-regen-all [--jobs N] [--only PAT] [--rerecord]  baseline every suite that has \
         none, in parallel; --rerecord also re-records the ones that do"
    );
    eprintln!(
        "  corpus-run-all [--jobs N] [--only PAT]  verify every committed baseline, in parallel"
    );
    eprintln!(
        "    Both retry a failed suite once, serially, and exit non-zero for an --only PAT that \
         matches nothing. run-all also exits non-zero when a suite fails both attempts, never \
         ran, or nothing was verified; regen-all lists such suites and exits zero. Each \
         attempt's output is in <target>/corpus-run/<suite-slug>-<action>-all.log (.retry.log \
         for the retry). An --only PAT beginning <corpus>/ lists only that corpus; any other \
         PAT lists every corpus, fetching any not yet cached."
    );
    eprintln!(
        "  ecosystem <run|list|refresh|cross> [pkg] [selector]  run an ecosystem package's own suite; \
         `list <pkg>` shows what a selector can name"
    );
    eprintln!("  check-ecosystem-anchors  ecosystem tags agree with the versions they track");
    eprintln!(
        "  check-compat-matrix   cross-check docs/reference/beam-compat-matrix.md against the BIF \
         inventory (module names [a-z_][a-z0-9_]*); reports malformed, repeated and \
         unrecognized-status rows, missing/stale rows and status mismatches; fast-fail gate"
    );
    eprintln!(
        "  check-doc-links       every docs/**.md path named in tracked or newly added source \
         must exist; catches a doc move or deletion that left a code reference behind"
    );
    eprintln!(
        "  check-doc-style       enforce the double-hyphen rule on docs/ and the top-level \
         *.md files; CLI flags, code blocks, tables and links are exempt; fast-fail gate"
    );
    eprintln!(
        "  check-examples        numbered examples/NN-name/ projects: dreamvm.toml, index link, \
         the five README sections, tracked File Map paths, matching Step N comments"
    );
    eprintln!(
        "  check-parity-hygiene  shrink-only anti-drift check blocking ERTS-costume symbols, \
         over-pinned test assertions, and retired crate names; fast-fail gate"
    );
    eprintln!(
        "  check-determinism-hygiene  guard against unapproved ambient clock/RNG sites in \
         dreamvm-core-*; fast-fail gate"
    );
    eprintln!(
        "  surface-inventory     render/verify docs/reference/rust-sdk/surface-inventory.md; \
         fails if a first-party verb or SDK module is untiered, or the page drifted \
         (--write to regenerate)"
    );
    eprintln!(
        "  prune-worktrees       remove stale, clean, unlocked .claude/worktrees/agent-* \
         worktrees + their Cargo targets. Flags: --dry-run, --strategy merged|ttl|both, \
         --ttl-days N"
    );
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

    let workspace_root = workspace::workspace_root()?;
    let cargo_target = target_dir(&workspace_root);
    let ported_nif_eject = cargo_target.join("preflight-ported-nif");
    let ported_nif_eject_str = ported_nif_eject.to_string_lossy().into_owned();
    let stock_oracle_cache = cargo_target.join("ported-nif-stock-oracle.txt");
    let stock_oracle_cache_str = stock_oracle_cache.to_string_lossy().into_owned();
    let _ = std::fs::remove_file(&stock_oracle_cache);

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
    let pre_and_main_stages: &[(&str, &[&str], Option<&str>)] = &[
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
            &[
                "nextest",
                "run",
                "-p",
                "rustler",
                "--features",
                "serde",
                "--no-fail-fast",
            ],
            None,
        ),
        (
            "Rustler serde doctests",
            &["test", "--doc", "-p", "rustler", "--features", "serde"],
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
        (
            "liveview parity clippy",
            &[
                "clippy",
                "--frozen",
                "--manifest-path",
                "acceptance/liveview_parity/Cargo.toml",
                "--all-targets",
                "--",
                "-D",
                "warnings",
            ],
            None,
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
    ];

    let stock_oracle_args = [
        "xtask",
        "check-rustler-oracle",
        "--save-stock",
        stock_oracle_cache_str.as_str(),
    ];
    let ported_nif_bin = workspace_root.join("acceptance/rustler_oracle/dreamvm");
    let ported_nif_bin_str = ported_nif_bin.to_string_lossy().into_owned();
    let ported_nif_build_args = [
        "run",
        "--quiet",
        "-p",
        "dreamvm-cli",
        "--",
        "build",
        "--locked",
        "--manifest",
        "acceptance/rustler_oracle/dreamvm.toml",
        "--output",
        ported_nif_bin_str.as_str(),
        "--eject",
        ported_nif_eject_str.as_str(),
    ];
    let dream_oracle_args = [
        "xtask",
        "check-rustler-oracle",
        "--dream-executable",
        ported_nif_bin_str.as_str(),
        "--reuse-stock",
        stock_oracle_cache_str.as_str(),
    ];
    let post_nextest_stages: &[(&str, &[&str], Option<&str>)] = &[
        ("doctest", &["test", "--workspace", "--doc"], None),
        (
            "default, native-only, and feature-unified Rust consumers",
            &["xtask", "check-sdk-consumer"],
            None,
        ),
        (
            "isolated Gleam .cache differential oracle",
            &["xtask", "check-gleam-cache-oracle"],
            None,
        ),
        (
            "OTP stdlib lowered signature corpus drift & coverage",
            &["xtask", "check-types-stdlib"],
            None,
        ),
        (
            "OTP stdlib documented spec coverage",
            &["xtask", "check-types-stdlib-coverage"],
            None,
        ),
        (
            "multi-OTP companion .beam EUnit suite",
            &["xtask", "test-companion-beams"],
            None,
        ),
        ("stock BEAM Rustler NIF oracle", &stock_oracle_args, None),
        // The same Rustler source linked into a `dreamvm build` executable is the
        // only exercise of the CLI VM's Rustler runtime, so it runs against the
        // committed lock and is compared with the captured stock oracle.
        (
            "assemble the Rustler NIF oracle",
            &ported_nif_build_args,
            None,
        ),
        (
            "assembled DREAM Rustler NIF oracle",
            &dream_oracle_args,
            None,
        ),
        // Criterion's test mode runs one smoke iteration for every native
        // boundary row. This verifies codec shape, service startup, concurrent
        // calls, and clean shutdown without treating debug timings as data.
        (
            "native boundary benchmark smoke",
            &["test", "--benches", "-p", "dreamvm"],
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
                "check",
                "--lint",
                "--deny-lints",
                // The lint walks each directory recursively (skipping `target/`
                // and dot directories), so new examples are covered as they land.
                "examples",
                "acceptance/liveview_parity/src",
                "acceptance/liveview_parity/tests",
                "crates/dreamvm-liveview/src",
                "crates/dreamvm-liveview/tests",
                "tests/external-consumers/native-sdk/src",
            ],
            None,
        ),
        // Retain the scheduled real-BEAM recursion check on an optimized
        // build and a bounded host thread stack.
        (
            "sieve stack regression (release)",
            &[
                "test",
                "-p",
                "dreamvm-host-runtime",
                "--release",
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
    let integrity: &[(&str, &[&str], Option<&str>)] = &[
        (
            "corpus-status",
            &["xtask", "corpus-status", "--check"],
            None,
        ),
        (
            "check-corpus-classification",
            &["xtask", "check-corpus-classification"],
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
        ("xtask check-profiles", &["xtask", "check-profiles"], None),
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
            "xtask check-compat-matrix",
            &["xtask", "check-compat-matrix"],
            None,
        ),
        ("xtask check-doc-links", &["xtask", "check-doc-links"], None),
        ("xtask check-doc-style", &["xtask", "check-doc-style"], None),
        ("xtask check-examples", &["xtask", "check-examples"], None),
        (
            "xtask check-parity-hygiene",
            &["xtask", "check-parity-hygiene"],
            None,
        ),
        (
            "xtask check-determinism-hygiene",
            &["xtask", "check-determinism-hygiene"],
            None,
        ),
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
        (
            "xtask check-companion-beams",
            &["xtask", "check-companion-beams"],
            None,
        ),
        // LAST: it compares the upstream suite candidates against the checked-in
        // baselines, so a missing or stale baseline surfaces here rather than
        // masking the checks above it.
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
    sweep.external("script tests", "bash", &["scripts/test-scripts.sh"]);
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
    for (label, args, rustflags) in pre_and_main_stages {
        sweep.stage(label, args, *rustflags);
    }

    // Overlap the 60-second idle `RUN_ERL_LOG_ALIVE_MINUTES=1` heartbeat wait
    // in `dream_run_erl_pipe_to` with the post-nextest doctest, SDK consumer,
    // Rustler oracle, and release regression stages. The test binaries are
    // already compiled by `nextest` above and run in isolated tempdirs via
    // `run_command_bounded` (so process-group reaping still covers Ctrl+C).
    #[cfg(unix)]
    let launcher_compat_handle = spawn_background_cargo_stage(
        "pinned launcher compatibility differential",
        &[
            "test",
            "-p",
            "dreamvm-cli",
            "--test",
            "dream_run_erl_pipe_to",
            "--test",
            "dream_compat_pinned_launchers",
            "compatibility_",
            "--no-fail-fast",
            "--",
            "--ignored",
            "--nocapture",
            "--test-threads=4",
        ],
    );

    for (label, args, rustflags) in post_nextest_stages {
        sweep.stage(label, args, *rustflags);
    }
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
    {
        let outcome = join_background_cargo_stage(
            "pinned launcher compatibility differential",
            launcher_compat_handle,
        );
        sweep.record("pinned launcher compatibility differential", outcome);
    }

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
    if args.starts_with(&["nextest", "run"]) {
        // Ensure failing test names and captured stdout/stderr are always
        // emitted in non-TTY / piped preflight logs while keeping passing
        // noise suppressed.
        if !args.contains(&"--status-level") {
            cmd.args(["--status-level", "fail"]);
        }
        if !args.contains(&"--final-status-level") {
            cmd.args(["--final-status-level", "fail"]);
        }
        if !args.contains(&"--failure-output") {
            cmd.args(["--failure-output", "immediate-final"]);
        }
        // Workspace BEAM fixtures drive Scheduler directly on libtest threads.
        // Match BEAM_INTERP_STACK_SIZE without changing isolated native or SDK
        // caller-boundary stages, or imposing a process-wide environment setting.
        if args.contains(&"--workspace") {
            cmd.env("RUST_MIN_STACK", "16777216");
        }
    }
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

#[cfg(unix)]
struct BackgroundStageResult {
    elapsed: std::time::Duration,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    outcome: Result<(), String>,
}

#[cfg(unix)]
fn spawn_background_cargo_stage(
    label: &'static str,
    args: &[&str],
) -> std::thread::JoinHandle<BackgroundStageResult> {
    let owned_args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    std::thread::spawn(move || {
        let stage_start = Instant::now();
        let mut cmd = Command::new("cargo");
        cmd.args(&owned_args);
        let (stdout, stderr, outcome) =
            match run_command_bounded(&mut cmd, std::time::Duration::from_secs(300)) {
                Ok(output) if output.status.success() => (output.stdout, output.stderr, Ok(())),
                Ok(output) => (
                    output.stdout,
                    output.stderr,
                    Err(format!(
                        "stage `{label}` failed (exit {})",
                        output.status.code().unwrap_or(-1)
                    )),
                ),
                Err(BoundedCommandError::Io(error)) => (
                    Vec::new(),
                    Vec::new(),
                    Err(format!(
                        "failed to spawn cargo for stage `{label}`: {error}"
                    )),
                ),
                Err(error) => {
                    let message = error.to_string();
                    (
                        Vec::new(),
                        Vec::new(),
                        Err(format!("stage `{label}` {message}")),
                    )
                }
            };
        BackgroundStageResult {
            elapsed: stage_start.elapsed(),
            stdout,
            stderr,
            outcome,
        }
    })
}

#[cfg(unix)]
fn join_background_cargo_stage(
    label: &str,
    handle: std::thread::JoinHandle<BackgroundStageResult>,
) -> Result<(), String> {
    eprintln!("preflight: {label} ...");
    let result = handle
        .join()
        .map_err(|_| format!("background worker for stage `{label}` panicked"))?;
    if !result.stdout.is_empty() {
        print!("{}", String::from_utf8_lossy(&result.stdout));
    }
    if !result.stderr.is_empty() {
        eprint!("{}", String::from_utf8_lossy(&result.stderr));
    }
    result.outcome?;
    eprintln!(
        "preflight: {label} ok ({:.1}s)",
        result.elapsed.as_secs_f32()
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

pub(crate) fn workspace_metadata() -> Result<cargo_metadata::Metadata, String> {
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

    /// The dispatch `match` in `main` is the source of truth for what
    /// subcommands exist; `usage()` must name every one of them.
    #[test]
    fn usage_names_every_dispatched_subcommand() {
        let source = include_str!("main.rs");
        let dispatch =
            &source[source.find("fn main()").unwrap()..source.find("fn exit_on_err").unwrap()];
        let usage =
            &source[source.find("fn usage()").unwrap()..source.find("fn cmd_preflight").unwrap()];
        let missing: Vec<&str> = dispatch
            .lines()
            .filter_map(|line| line.trim().strip_prefix("Some(\""))
            .filter_map(|rest| rest.split('"').next())
            .filter(|name| !usage.contains(name))
            .collect();
        assert!(missing.is_empty(), "usage() omits: {missing:?}");
    }
}
