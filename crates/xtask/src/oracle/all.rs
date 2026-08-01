//! `gen-all-oracles` subcommand: run every individual gen-X-oracle spot-check
//! and aggregate results into a single pass/fail report.
//!
//! # Purpose
//!
//! Useful for pre-tag verification (Z4) and CI: a single command that confirms
//! every committed oracle is still consistent with the pinned OTP toolchain.
//!
//! # Policy
//!
//! Each oracle generator runs in sequence. A failure in one generator does NOT
//! abort the remaining generators -- all oracles are checked and the full
//! report is printed before returning an error. This surfaces all drift at once
//! rather than stopping at the first failure.
//!
//! # Crate coverage
//!
//! Oracles with xtask spot-check generators (OTP-backed):
//!   dreamvm-bif-erlang     -- gen-zlib-oracle     (zlib_oracle.toml; FULL
//!                             regenerator -- drives zlib:compress/gzip/zip on
//!                             each compression entry's input_hex and re-authors
//!                             compressed_hex from OTP's binary output. Error
//!                             and decompression-only entries are curated
//!                             (exception type/reason is OTP-stable; not driven
//!                             by the compression path). The aggregate sweep runs
//!                             it in verify-only mode -- regenerate-in-memory +
//!                             byte-compare, no write -- so it never dirties the
//!                             worktree. `gen-zlib-oracle` remains the real
//!                             (writing) regenerator)
//!   dreamvm-bif-erlang     -- gen-bif-oracle      (bif_oracle.toml; full
//!                             regenerator -- drives `apply(erlang,'F',[Args])` per
//!                             entry. The aggregate sweep runs it in verify-only
//!                             mode -- regenerate-in-memory + byte-compare, no
//!                             write -- so it never dirties the worktree)
//!   dreamvm-bif-erlang     -- gen-counters-oracle (counters_oracle.toml; PARTIAL
//!                             regenerator -- drives each entry's otp_expr (fresh
//!                             counter ref + mutate + deterministic scalar
//!                             projection: a cell value via get/2, or size /
//!                             maps:size of info/1) and authors expected_value
//!                             from OTP. Curated: the two info/1 memory entries
//!                             (representation-dependent byte count) and the four
//!                             expected_exception entries (out-of-range index /
//!                             non-counter ref -> badarg; harness is value-only).
//!                             The aggregate sweep runs it in verify-only mode)
//!   dreamvm-interp         -- gen-interp-oracle   (interp_oracle.toml; full
//!                             regenerator -- loads each committed .beam fixture
//!                             and evaluates Fixture:Function(Args). The
//!                             aggregate sweep runs it in verify-only mode)
//!   dreamvm-loader         -- gen-loader-oracle   (loader_oracle.toml; full
//!                             regenerator -- projects module, export, and
//!                             function metadata through beam_disasm:file/1.
//!                             The aggregate sweep runs it in verify-only mode)
//!   dreamvm-process        -- gen-process-oracle  (process_oracle.toml; partial
//!                             regenerator -- drives each driveable entry's
//!                             otp_expr (the oracle_tag -> canonical-lifecycle/
//!                             projection harness) per entry. The aggregate sweep
//!                             runs it in verify-only mode. The 2 curated status
//!                             entries are the carve-out -- their ProcessStatus
//!                             projection is not BEAM-observable from a one-liner)
//!   dreamvm-mailbox        -- gen-mailbox-oracle  (mailbox_oracle.toml; FULL
//!                             regenerator -- drives each of the 15 entries'
//!                             otp_expr (same oracle_tag -> otp_expr harness as
//!                             maps/process) and authors expected_value as a
//!                             {consumed,remaining} or {first,second,remaining}
//!                             tuple. All 15 entries are deterministic; no curated
//!                             entries. The aggregate sweep runs it in verify-only
//!                             mode so the worktree stays clean)
//!   dreamvm-sched          -- gen-gc-oracle       (gc_stress_oracle.toml; FULL
//!                             regenerator for the gc_stress oracle -- drives each
//!                             of the 4 entries' otp_expr (the gc_stress recurrence
//!                             inlined) and authors expected_value from OTP. The
//!                             gc_accounting oracle is curated -- DREAM-internal
//!                             structural invariants, not OTP-comparable byte-for-
//!                             byte. The aggregate sweep runs gc-oracle in verify-
//!                             only mode)
//!   dreamvm-bif-lists      -- gen-lists-oracle    (lists_oracle.toml; full
//!                             regenerator -- drives `apply(lists,'F',[Args])` per
//!                             entry. The aggregate sweep runs it in verify-only
//!                             mode. The 10 ho_only entries are the curated
//!                             carve-out -- their fun is not stored in the TOML)
//!   dreamvm-bif-maps       -- gen-maps-oracle     (maps_oracle.toml; full
//!                             regenerator -- drives each entry's otp_expr (the
//!                             oracle_tag -> canonical-input/projection harness)
//!                             per entry. The aggregate sweep runs it in
//!                             verify-only mode. The 6 ho_skip entries are the
//!                             curated carve-out -- their fun is not in the TOML)
//!   dreamvm-persistent-term -- gen-persistent-term-oracle (persistent_term_oracle.toml;
//!                             PARTIAL regenerator -- drives each entry's otp_expr (isolated
//!                             put/get/erase calls using unique tuple keys) and authors
//!                             expected_value from OTP. Curated: get0/info0 (global OTP node
//!                             state) and exception entries (the harness is value-only). The
//!                             aggregate sweep runs it in verify-only mode)
//!   dreamvm-code-server    -- gen-code-server-oracle (code_server_oracle.toml;
//!                             PARTIAL regenerator -- drives the 3 driveable
//!                             code: BIF entries' otp_expr (which/is_loaded
//!                             classification projections, never an absolute
//!                             path) and authors expected_value from OTP. The 18
//!                             curated entries (two-version model, boot-script
//!                             parser, on_load detection, registry purge) are
//!                             non-driveable through a headless code: call and
//!                             read through verbatim. The aggregate sweep runs it
//!                             in verify-only mode)
//!   dreamvm-ets            -- gen-ets-oracle      (ets_oracle.toml; PARTIAL regenerator --
//!                             drives each entry's otp_expr (self-contained table construct
//!                             + BIF call + scalar projection) and authors expected_value from
//!                             OTP. Curated: expected_tag entries, select_self (non-deterministic
//!                             pid), multi-projection entries with " / " separator, and
//!                             expected_exception entries (harness is value-only). The aggregate
//!                             sweep runs it in verify-only mode)
//!   dreamvm-bif-crypto     -- gen-crypto-oracle   (crypto_oracle.toml; full
//!                             regenerator -- drives crypto:hash/2, hash_xof/3,
//!                             mac/4 per entry and hex-encodes OTP's output. The
//!                             aggregate sweep runs it in verify-only mode. One
//!                             curated carve-out: hash_notsup_unknown_atom
//!                             (DREAM error:notsup vs OTP error:badarg))
//!   dreamvm-bif-asn1       -- gen-asn1-oracle     (asn1_ber_oracle.toml;
//!                             `gen-asn1-oracle` fully regenerates, but the
//!                             aggregate sweep here runs it in verify-only mode
//!                             -- regenerate-in-memory + compare, no write --
//!                             so it never dirties the worktree)
//!   dreamvm-bif-pg         -- gen-pg-oracle       (pg_oracle.toml)
//!   dreamvm                -- gen-application-oracle (application_oracle.toml;
//!                             PARTIAL regenerator: app-not-loaded / set_env
//!                             round-trip subset authored from OTP, state-
//!                             dependent entries curated. gen-all-oracles runs
//!                             it in verify-only mode)
//!                             ADR 0012: crate removed from main; oracle preserved for
//!                             potential rust-ac branch revival, run against live OTP.
//!   dreamvm-logging        -- gen-logger-oracle   (logger_oracle.toml)
//!   dreamvm-error          -- gen-exception-oracle (exception_oracle.toml;
//!                             10 exception scenarios: badarg / badarith /
//!                             badmatch / function_clause / case_clause /
//!                             if_clause / undef / badfun / badarity /
//!                             system_limit. `gen-exception-oracle` fully
//!                             regenerates from OTP; the aggregate sweep here
//!                             runs it in verify-only mode -- regenerate-in-
//!                             memory + byte-compare, no write -- so it never
//!                             dirties the worktree. See ADR 0008)
//!
//! Conditionally-live oracles (require external build; skip gracefully when unavailable):
//!   dreamvm-bif-jiffy      -- gen-jiffy-oracle     (jiffy_oracle.toml; FULL
//!                             regenerator -- jiffy is a community NIF, not
//!                             OTP-bundled, so the pinned reference is the real
//!                             jiffy NIF built from source at tag 2.0.1; drives
//!                             each driveable entry's jiffy_expr and authors
//!                             expected_value from the NIF. gen-all-oracles runs
//!                             it in verify-only mode -- regenerate-in-memory +
//!                             byte-compare, no write. Curated entries: the
//!                             object-to-map divergences + every exception entry.
//!                             Skips gracefully when git/cc/mise unavailable)
//!
//! Hand-curated oracles (no spot-check generator):
//!   dreamvm-distribution   -- no static oracle file; conformance tested via
//!                             live-node round-trip integration tests (C2+)
//!   dreamvm-node           -- no static oracle file; same rationale as above
//!
//! See ADR 0008 for the oracle curation policy.

use super::{
    gen_logger_oracle, gen_pg_oracle, verify_application_oracle, verify_asn1_oracle,
    verify_bif_oracle, verify_code_server_oracle, verify_counters_oracle, verify_crypto_oracle,
    verify_ets_oracle, verify_exception_oracle, verify_gc_oracle, verify_interp_oracle,
    verify_jiffy_oracle, verify_lists_oracle, verify_loader_oracle, verify_mailbox_oracle,
    verify_maps_oracle, verify_messaging_oracle, verify_persistent_term_oracle,
    verify_process_oracle, verify_zlib_oracle, verify_zstd_oracle,
};

/// Type alias for a single generator row: (subcommand-label, crate-name, generator-fn).
type GeneratorRow = (&'static str, &'static str, fn() -> Result<(), String>);

/// A single oracle entry in the aggregated run.
struct OracleRun {
    /// The xtask subcommand name (for display).
    label: &'static str,
    /// The crate whose oracle is being spot-checked.
    crate_name: &'static str,
    /// Outcome: Ok(()) = pass, Err(msg) = fail.
    result: Result<(), String>,
}

/// Run every OTP-backed oracle generator in sequence, collect results, print
/// a summary, and return an error if any generator failed.
///
/// All generators are attempted regardless of earlier failures so that the
/// full report reflects the current drift surface.
pub fn gen_all_oracles() -> Result<(), String> {
    // Table of (subcommand-label, crate, generator-fn).
    // Each entry is tried in order; failures accumulate but do not abort.
    let generators: &[GeneratorRow] = &[
        // verify-only: regenerates in memory from OTP (driving each compression
        // entry's zlib:Function(<<input>>) via erl -noshell) and compares
        // compressed_hex byte-for-byte, never writes, so the aggregate sweep
        // does not dirty the worktree. `gen-zlib-oracle` remains the real
        // (writing) regenerator. Error and decompression-only entries are
        // read through verbatim (curated -- the exception type/reason is
        // OTP-stable and not driven by the compression path).
        ("gen-zlib-oracle", "dreamvm-bif-erlang", verify_zlib_oracle),
        // verify-only: regenerates zstd_oracle.toml in memory from OTP's own
        // `zstd` module (frame bytes + frame header projection, parameter
        // reads and their error shapes, dictionary ids) and compares
        // byte-for-byte, never writes. `gen-zstd-oracle` remains the real
        // (writing) regenerator. No curated carve-out: every authored field is
        // driven.
        ("gen-zstd-oracle", "dreamvm-bif-zstd", verify_zstd_oracle),
        // verify-only: regenerates in memory from OTP (driving each entry's
        // erlang:Function(Args)) and compares byte-for-byte, never writes, so
        // the aggregate sweep does not dirty the worktree. `gen-bif-oracle`
        // remains the real (writing) regenerator.
        ("gen-bif-oracle", "dreamvm-bif-erlang", verify_bif_oracle),
        // verify-only: regenerates counters_oracle.toml in memory from OTP
        // (driving each entry's otp_expr -- fresh counter ref + mutate + scalar
        // projection) and compares byte-for-byte, never writes, so the aggregate
        // sweep does not dirty the worktree. `gen-counters-oracle` remains the
        // real (writing) regenerator. Curated entries (the two info/1 memory
        // entries -- representation-dependent byte count -- and the four
        // expected_exception entries) are read through verbatim.
        (
            "gen-counters-oracle",
            "dreamvm-bif-erlang",
            verify_counters_oracle,
        ),
        // verify-only: regenerates in memory from OTP (driving the committed
        // .beam fixtures) and compares byte-for-byte, never writes, so the
        // aggregate sweep does not dirty the worktree. `gen-interp-oracle`
        // remains the real (writing) regenerator.
        ("gen-interp-oracle", "dreamvm-interp", verify_interp_oracle),
        // verify-only: regenerate the stable beam_disasm:file/1 projection for
        // every curated loader fixture, then compare it byte-for-byte. The
        // writing `gen-loader-oracle` command remains the authoritative refresh.
        ("gen-loader-oracle", "dreamvm-loader", verify_loader_oracle),
        // verify-only: regenerates in memory from OTP (driving each driveable
        // entry's otp_expr) and compares byte-for-byte, never writes, so the
        // aggregate sweep does not dirty the worktree. `gen-process-oracle`
        // remains the real (writing) regenerator. The 2 curated status entries
        // are the carve-out -- their ProcessStatus projection is not BEAM-
        // observable, so they are read through verbatim.
        (
            "gen-process-oracle",
            "dreamvm-process",
            verify_process_oracle,
        ),
        // verify-only: regenerates in memory from OTP (driving each entry's
        // otp_expr -- the {consumed, remaining} tuple projection) and compares
        // byte-for-byte, never writes, so the aggregate sweep does not dirty the
        // worktree. `gen-mailbox-oracle` remains the real (writing) regenerator.
        // All 15 entries are otp_regen; no curated entries.
        (
            "gen-mailbox-oracle",
            "dreamvm-mailbox",
            verify_mailbox_oracle,
        ),
        (
            "gen-messaging-oracle",
            "dreamvm-messaging",
            verify_messaging_oracle,
        ),
        // verify-only: regenerates gc_stress_oracle.toml in memory from OTP
        // (driving each entry's inlined gc_stress recurrence) and compares
        // byte-for-byte, never writes. `gen-gc-oracle` remains the real (writing)
        // regenerator. The gc_accounting oracle is curated and not byte-compared.
        ("gen-gc-oracle", "dreamvm-sched", verify_gc_oracle),
        // verify-only: regenerates in memory from OTP (driving each entry's
        // apply(lists,'F',[Args])) and compares byte-for-byte, never writes, so
        // the aggregate sweep does not dirty the worktree. `gen-lists-oracle`
        // remains the real (writing) regenerator.
        ("gen-lists-oracle", "dreamvm-bif-lists", verify_lists_oracle),
        // verify-only: regenerates in memory from OTP (driving each entry's
        // otp_expr) and compares byte-for-byte, never writes, so the aggregate
        // sweep does not dirty the worktree. `gen-maps-oracle` remains the real
        // (writing) regenerator. The 6 ho_skip entries are the curated carve-out
        // -- their fun is not stored in the TOML.
        ("gen-maps-oracle", "dreamvm-bif-maps", verify_maps_oracle),
        // verify-only: regenerates persistent_term_oracle.toml in memory from
        // OTP (driving each entry's otp_expr -- isolated put/get/erase calls
        // using unique tuple keys) and compares byte-for-byte, never writes, so
        // the aggregate sweep does not dirty the worktree. `gen-persistent-term-
        // oracle` remains the real (writing) regenerator. Curated entries (get0/
        // info0 global-state-dependent and exception entries) are read through
        // verbatim.
        (
            "gen-persistent-term-oracle",
            "dreamvm-persistent-term",
            verify_persistent_term_oracle,
        ),
        // verify-only: regenerates code_server_oracle.toml in memory from OTP
        // (driving the 3 driveable code: BIF entries' otp_expr -- which/is_loaded
        // classifications) and compares byte-for-byte, never writes, so the
        // aggregate sweep does not dirty the worktree. `gen-code-server-oracle`
        // remains the real (writing) regenerator. The 18 curated entries (the
        // two-version model, boot-script parser, on_load detection, registry
        // purge -- all non-driveable through a headless code: call) are read
        // through verbatim.
        (
            "gen-code-server-oracle",
            "dreamvm-code-server",
            verify_code_server_oracle,
        ),
        // verify-only: regenerates ets_oracle.toml in memory from OTP (driving
        // each entry's otp_expr -- self-contained table-construct + BIF call +
        // scalar projection) and compares byte-for-byte, never writes, so the
        // aggregate sweep does not dirty the worktree. `gen-ets-oracle` remains
        // the real (writing) regenerator. Curated entries (expected_tag entries,
        // select_self non-deterministic pid, multi-projection entries with " / "
        // separator, and expected_exception entries) are read through verbatim.
        ("gen-ets-oracle", "dreamvm-ets", verify_ets_oracle),
        // verify-only: regenerates in memory from OTP (driving each entry's
        // crypto:hash/mac/hash_xof call) and compares byte-for-byte, never
        // writes, so the aggregate sweep does not dirty the worktree.
        // `gen-crypto-oracle` remains the real (writing) regenerator.
        (
            "gen-crypto-oracle",
            "dreamvm-bif-crypto",
            verify_crypto_oracle,
        ),
        // verify-only: regenerates in memory and compares, never writes, so
        // the aggregate sweep does not dirty the worktree (the other
        // generators are already read-only spot-checks). `gen-asn1-oracle`
        // remains the real regenerator.
        ("gen-asn1-oracle", "dreamvm-bif-asn1", verify_asn1_oracle),
        ("gen-pg-oracle", "dreamvm-bif-pg", gen_pg_oracle),
        // verify-only: PARTIAL regenerator. The deterministic, environment-
        // independent subset (app-not-loaded / not-started paths + self-contained
        // set_env round-trips) is regenerated in memory by driving each entry's
        // otp_expr through `erl -noshell` and compared byte-for-byte, never
        // written, so the aggregate sweep does not dirty the worktree.
        // `gen-application-oracle` remains the real (writing) regenerator.
        // State-dependent entries (which_applications/0, loaded_applications/0,
        // get_key(kernel,vsn) version string, the start/ensure_all_started ENOENT
        // filesystem errors) are curated -- read through verbatim. The crate is
        // dreamvm (the dreamvm-application crate was retired by ADR 0012; the OTP
        // AC is canonical and its boot integration tests live in dreamvm).
        (
            "gen-application-oracle",
            "dreamvm",
            verify_application_oracle,
        ),
        ("gen-logger-oracle", "dreamvm-logging", gen_logger_oracle),
        // verify-only: regenerates in memory from OTP and compares byte-for-byte,
        // never writes, so the aggregate sweep does not dirty the worktree.
        // `gen-exception-oracle` remains the real (writing) regenerator.
        (
            "gen-exception-oracle",
            "dreamvm-error",
            verify_exception_oracle,
        ),
        // verify-only: regenerates jiffy_oracle.toml in memory by driving each
        // driveable entry's jiffy_expr through the real jiffy NIF (built from
        // source at the pinned tag) and compares byte-for-byte, never writes, so
        // the aggregate sweep does not dirty the worktree. `gen-jiffy-oracle`
        // remains the real (writing) regenerator. Curated entries (the
        // object-to-map divergences and every expected_exception entry -- the
        // value-only harness cannot represent a raise) are read through verbatim.
        // Conditionally-live: skips gracefully (Ok) when the NIF-build toolchain
        // (git + cc + mise/erl) is unavailable.
        ("gen-jiffy-oracle", "dreamvm-bif-jiffy", verify_jiffy_oracle),
    ];

    let mut runs: Vec<OracleRun> = Vec::with_capacity(generators.len());

    for (label, crate_name, generator) in generators {
        eprintln!("gen-all-oracles: running {label} ({crate_name}) ...");
        let result = generator();
        let ok = result.is_ok();
        runs.push(OracleRun {
            label,
            crate_name,
            result,
        });
        if ok {
            eprintln!("gen-all-oracles: {label} PASS");
        } else {
            eprintln!("gen-all-oracles: {label} FAIL");
        }
    }

    // Print summary table.
    eprintln!();
    eprintln!("gen-all-oracles: === Summary ===");
    eprintln!("{:<40} {:<30} Result", "Subcommand", "Crate");
    eprintln!("{}", "-".repeat(80));
    for run in &runs {
        let status = if run.result.is_ok() { "PASS" } else { "FAIL" };
        eprintln!("{:<40} {:<30} {}", run.label, run.crate_name, status);
    }
    eprintln!();

    // Hand-curated / deferred oracles -- informational only.
    eprintln!("Hand-curated oracles (no spot-check generator; see ADR 0008):");
    eprintln!(
        "  dreamvm-distribution  -- no static oracle; \
         conformance via live-node round-trip (C2+)"
    );
    eprintln!(
        "  dreamvm-node          -- no static oracle; \
         same rationale as dreamvm-distribution"
    );
    eprintln!(
        "  dreamvm-bif-jiffy     -- gen-jiffy-oracle is a full regenerator in the \
         table above (verify-only here); skips gracefully when git/cc/mise unavailable"
    );
    eprintln!();

    let pass_count = runs.iter().filter(|r| r.result.is_ok()).count();
    let fail_count = runs.len() - pass_count;

    if fail_count == 0 {
        eprintln!(
            "gen-all-oracles: all {pass_count} oracles PASS \
             (gen-jiffy-oracle skips gracefully when build env unavailable); \
             2 fully hand-curated oracles documented above"
        );
        Ok(())
    } else {
        // Collect failure messages for the final error string.
        let failures: Vec<String> = runs
            .into_iter()
            .filter_map(|r| r.result.err().map(|msg| format!("  {}: {msg}", r.label)))
            .collect();

        Err(format!(
            "{fail_count}/{} OTP-backed oracle(s) failed:\n{}",
            pass_count + fail_count,
            failures.join("\n")
        ))
    }
}
