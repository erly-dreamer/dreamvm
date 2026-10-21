//! Oracle subcommands: regenerate / spot-check committed oracles against the
//! pinned OTP.
//!
//! Each oracle generator lives in its own module. Helpers that are genuinely
//! shared across generators live here so per-module code stays minimal.
//!
//! See ADR 0008 (and its "Generator must regenerate" amendment) for the oracle
//! curation policy.
//!
//! # Regenerator inventory + reproducibility state
//!
//! The ADR 0008 amendment requires every Required-tier oracle to have a *full
//! regenerator*: `gen-<name>-oracle` drives the pinned OTP over the entire
//! committed input set and rewrites the oracle from OTP's actual output, with a
//! narrow `curated = true` carve-out for genuinely-non-reproducible entries.
//!
//! Migration to that shape is in progress. Current state:
//!
//! Full regenerators (write the oracle from OTP output; verify mode compares
//! byte-for-byte and is what `gen-all-oracles` runs):
//!   - `gen-asn1-oracle`      (asn1_ber_oracle.toml) -- drives asn1rt_nif.
//!   - `gen-bif-oracle`       (bif_oracle.toml) -- drives `apply(erlang, 'F',
//!     [Args])` per entry; authors every `expected_value` (and cross-checks the
//!     exception class) from OTP. The `oracle_tag` process BIFs are the curated
//!     carve-out (non-deterministic pids/refs; read through verbatim).
//!   - `gen-interp-oracle`    (interp_oracle.toml) -- loads each committed
//!     `.beam` fixture (`erl -noshell -pa <fixtures>`) and evaluates
//!     `Fixture:Function(Args)`, authoring every `expected_value` /
//!     `expected_reason` from OTP's actual output on the actual committed
//!     bytecode.
//!   - `gen-loader-oracle`    (loader_oracle.toml) -- projects module names,
//!     exports, and function metadata from `beam_disasm:file/1` for the full
//!     curated fixture set.
//!   - `gen-crypto-oracle`    (crypto_oracle.toml) -- drives every
//!     `crypto:hash/2`, `crypto:hash_xof/3`, `crypto:mac/4` entry through `erl
//!     -noshell` and hex-encodes OTP's actual digest / MAC. One curated
//!     carve-out: `hash_notsup_unknown_atom` pins DREAM's `error:notsup` for an
//!     unknown algorithm atom (OTP raises `error:badarg`).
//!   - `gen-lists-oracle`     (lists_oracle.toml) -- drives `apply(lists, 'F',
//!     [Args])` per entry; authors every non-HO `expected_value` (via the
//!     shared `dream_oracle_fmt:fmt/1`) and cross-checks each exception
//!     class + reason from OTP. The 10 `ho_only = true` entries are the curated
//!     carve-out (their `fun` argument is not stored in the TOML, so the generic
//!     `apply` path cannot reconstruct the call). They are read through here and
//!     executed exactly by the scheduled test-harness higher-order replay.
//!   - `gen-maps-oracle`      (maps_oracle.toml) -- drives each entry's
//!     `otp_expr` (a complete Erlang expression: constructs the canonical map
//!     input, calls `maps:F(...)`, applies the projection the consuming test
//!     mirrors) and authors every non-HO `expected_value` / `expected_reason`
//!     from OTP via the shared `dream_oracle_fmt:fmt/1`. This is the reusable
//!     `oracle_tag` -> `otp_expr` harness: when a BIF's inputs cannot be
//!     expressed in the term-notation `args` (here `Term::Map`) and the test
//!     compares a projection rather than the raw result, the canonical input +
//!     projection round-trip through a single OTP expression stored in the TOML.
//!     The 6 `ho_skip` entries are the curated carve-out (their `fun` is not in
//!     the TOML; spot-checked against OTP -- same residual as the lists
//!     `ho_only` rows).
//!   - `gen-process-oracle`   (process_oracle.toml) -- PARTIAL regenerator via
//!     the same `oracle_tag` -> `otp_expr` harness as maps. Each driveable entry
//!     spins up an ISOLATED subject process, runs the exact lifecycle (spawn /
//!     link / monitor / trap_exit / demonitor-flush), and projects the BEAM-
//!     observable equivalent the consuming test compares (a mailbox message
//!     count, a DOWN-message count, or an aliveness boolean); the generator
//!     authors those `expected_value`s from OTP via `dream_oracle_fmt:fmt/1`. The
//!     2 `curated` status entries are the carve-out: their DREAM-side projection
//!     is the `ProcessStatus::Exiting` variant (plus the kill case's no-message
//!     invariant), which `is_process_alive/1` flattens to a lossy boolean, so
//!     authoring them from OTP would weaken the assertion -- read through
//!     verbatim, manually verified against `erl_proc_sig_queue.c`.
//!   - `gen-gc-oracle`        (gc_stress_oracle.toml) -- FULL regenerator for the
//!     gc_stress oracle. Each of the 4 entries carries an `otp_expr` that inlines
//!     the gc_stress recurrence (`F = fun F(0,A)->A; F(N,A) when N>0 -> F(N-1,
//!     A+N*3+3) end, F(N,0)`) and drives it via OTP to author `expected_value`.
//!     All 4 entries are deterministic (pure arithmetic; no curated entries).
//!     The gc_accounting oracle (gc_accounting_oracle.toml) remains curated:
//!     its fields document DREAM-internal structural invariants (minor_gcs
//!     monotonicity, reduction accounting) and OTP reference data that is NOT
//!     compared byte-for-byte against DREAM (DREAM's collector and reduction
//!     granularity differ from OTP's). See gc.rs for the full rationale.
//!   - `gen-trace-oracle --write` (trace_oracle.toml) -- captures the live
//!     tracer-message sequence via an embedded escript (audited regeneration).
//!   - `gen-persistent-term-oracle` (persistent_term_oracle.toml) -- PARTIAL
//!     regenerator via the `otp_expr` harness. Entries with `otp_expr` are
//!     driven through `erl -noshell` and `expected_value` is authored from OTP.
//!     Curated carve-outs: `get0_*` / `info0_*` (depend on the running OTP
//!     node's global persistent_term store -- not isolatable per-entry), exception entries
//!     (`put_new_existing_different_value_raises_badarg`,
//!     `get1_absent_key_raises_badarg` -- the harness is value-only). The
//!     aggregate sweep runs `verify_persistent_term_oracle` in verify-only mode.
//!   - `gen-counters-oracle`  (counters_oracle.toml) -- PARTIAL regenerator via
//!     the `otp_expr` harness. A `counters` ref is opaque, so each driveable
//!     entry's `otp_expr` constructs a fresh counter array, mutates it (add /
//!     sub / put), and projects a deterministic scalar (a cell value via get/2,
//!     or `size` / `maps:size` of info/1); the generator authors every
//!     `expected_value` from OTP via `dream_oracle_fmt:fmt/1`. Covers new/2 (both
//!     `[atomics]` and `[write_concurrency]` kinds + `[]` default), get / add /
//!     sub / put (negative deltas + 64-bit two's-complement wraparound), and
//!     info/1 (backend-specific map shape). Curated carve-outs: the two `info/1`
//!     `memory` entries (representation-dependent byte count, not a reproducible
//!     scalar -- the consuming test asserts non-negative-integer only) and the
//!     four `expected_exception` entries (out-of-range index / non-counter ref
//!     raise `badarg`; the harness is value-only). The aggregate sweep runs
//!     `verify_counters_oracle` in verify-only mode.
//!   - `gen-ets-oracle`       (ets_oracle.toml) -- PARTIAL regenerator via the
//!     `otp_expr` harness. Entries with `otp_expr` (value entries whose
//!     `otp_verification` expression projects a single deterministic scalar) are
//!     driven through `erl -noshell` and `expected_value` is authored from OTP.
//!     Curated carve-outs: `expected_tag` entries (structural/non-scalar --
//!     `new_set_returns_table_id`, `new_bag_allows_multiple_per_key`,
//!     `give_away_transfer_message_shape`), `select_self_returns_caller_pid`
//!     (non-deterministic caller pid), multi-projection entries whose
//!     `expected_value` documents multiple OTP assertions in a single field
//!     (`select_body_list_*` entries with `" / "` separator), and all
//!     `expected_exception` entries (the harness is value-only). The aggregate
//!     sweep runs `verify_ets_oracle` in verify-only mode.
//!   - `gen-jiffy-oracle`     (jiffy_oracle.toml) -- FULL regenerator. jiffy is
//!     a community NIF, NOT OTP-bundled, so the pinned *reference toolchain* is
//!     the real jiffy NIF built from source at tag `2.0.1` (SHA
//!     `b74c78357478237b6eae2c60df3938c71e0cee3e`), driven under OTP 29.0.5.
//!     Each driveable entry carries a self-contained `jiffy_expr` (a
//!     `jiffy:encode/1` / `jiffy:decode/1` call on a literal); the generator
//!     authors `expected_value` from the NIF -- encode entries author the raw
//!     JSON text (`~s`), decode entries author canonical numeric term notation
//!     (`dream_oracle_fmt:fmt/1`). Curated carve-outs (read through verbatim):
//!     (1) the two object-to-map decode entries, where DREAM intentionally
//!     diverges from jiffy (DREAM returns a map, jiffy returns the EJSON tuple)
//!     -- authoring from the NIF would change the oracle to disagree with DREAM
//!     (the ADR 0008 trap); (2) every `expected_exception` entry -- the value-
//!     only harness cannot represent a raise (same carve-out as ets / counters),
//!     and several of those are ALSO documented divergences (the reason term
//!     differs from jiffy). Conditionally-live: the writing generator and the
//!     verify path both skip gracefully when the NIF-build toolchain (git + cc +
//!     mise/erl + erl_nif.h) is unavailable. `verify_jiffy_oracle` is wired into
//!     `gen-all-oracles` in verify-only mode.
//!   - `gen-code-server-oracle` (code_server_oracle.toml) -- PARTIAL
//!     regenerator via the `otp_expr` harness. Three `code:` BIFs project a
//!     deterministic, environment-stable scalar -- the CLASSIFICATION of the
//!     result, never an absolute path: `code:which(<absent>)` -> `non_existing`,
//!     `code:is_loaded(<absent>)` -> `false`, `code:is_loaded(<loaded>)` ->
//!     `file_tuple` (the `{file, _}` shape, dropping the path OTP and DREAM
//!     never agree on). The generator drives each through `erl -noshell` and
//!     authors `expected_value` from OTP; the consuming test runs the BEAM-
//!     observable equivalent against the real DREAM `CodePath` / `CodeServer`.
//!     Curated carve-out (18 entries, read through verbatim): the two-version
//!     model (`load_*`: `loaded`/`upgraded`/`not_purged` name OTP's PRIVATE
//!     `code_server.erl::load_code/4` state machine -- no headless `code:` BIF
//!     returns them), the boot-script parser (`boot_*` + `on_load_*`: structural
//!     shape checks of DREAM's `parse_boot_script` vs `init.erl`'s private
//!     `eval_script/2`), and registry purge (`*_purge_*`: DREAM registry
//!     `remove_old` legs). Each curated entry carries a concrete `curated_reason`
//!     citing its OTP source. The aggregate sweep runs
//!     `verify_code_server_oracle` in verify-only mode.
//!   - `gen-application-oracle` (application_oracle.toml) -- PARTIAL regenerator
//!     via the `otp_expr` harness. Ten `application:` calls project a
//!     deterministic, environment-INDEPENDENT scalar: the app-not-loaded /
//!     not-started paths (`get_env/2` absent -> `undefined`, `get_env/3` absent
//!     -> the echoed Default, `get_key/2` / `get_all_key/1` absent ->
//!     `undefined`, `get_all_env/1` absent -> `[]`, `stop/1` not-started ->
//!     `{error,{not_started,App}}`, `get_application/1` unowned -> `undefined`)
//!     plus self-contained `set_env` round-trips whose value the expression
//!     supplies (`set_env`+`get_env/2` -> `{ok,Val}`, `get_env/3` present ->
//!     the stored value, `get_all_env/1` after set -> `[{Key,Val}]`). Given a
//!     running AC (which owns `ac_tab`), each result is fixed by the call
//!     arguments alone; OTP and DREAM (real `application_controller.beam` --
//!     ADR 0012) answer identically. The generator drives each through
//!     `erl -noshell` (wrapped in `begin..end` so the multi-statement set_env
//!     entries evaluate to their last expression) and authors `expected_value`
//!     from OTP; the consuming test boots the real OTP AC and runs the BEAM-
//!     observable equivalent through DREAM. Curated carve-out (5 entries, read
//!     through verbatim): `which_applications/0` / `loaded_applications/0`
//!     (snapshot the node's running/loaded set -- differs OTP vs DREAM, drifts),
//!     `get_key(kernel,vsn)` (version string bumps with OTP), and the
//!     `start/1` / `ensure_all_started/1` missing-app errors (embed the
//!     platform's `strerror(ENOENT)` text -- not portable). The crate is
//!     `dreamvm` (the `dreamvm-application` crate was retired by ADR 0012). The
//!     aggregate sweep runs `verify_application_oracle` in verify-only mode.
//!   - `gen-zlib-oracle`      (zlib_oracle.toml) -- FULL regenerator. Drives
//!     `zlib:compress/gzip/zip(<<input>>)` per compression entry via `erl
//!     -noshell` and re-authors each entry's `compressed_hex` from OTP's
//!     binary output. zlib compression is deterministic (same level, same
//!     implementation), so a no-op regeneration is byte-identical. Error entries
//!     and decompression-only entries are curated -- the exception type/reason
//!     and the decompression `compressed_hex` are derived from (and
//!     byte-identical to) the corresponding compression entry's OTP output,
//!     so they are read through verbatim. `verify_zlib_oracle` is wired into
//!     `gen-all-oracles` in verify-only mode (regenerate-in-memory + byte-
//!     compare, never writes, so the aggregate sweep stays clean).
//!   - `gen-zstd-oracle`      (zstd_oracle.toml) -- FULL regenerator. Drives
//!     the pinned OTP's `zstd` module: `zstd:compress/1,2` for each frame
//!     entry, `zstd:get_frame_header/1` over that frame, `zstd:get_parameter/2`
//!     (after the entry's optional `set_parameter/3`) for each parameter entry,
//!     and `zstd:get_dict_id/1` for each dict entry. Every authored field comes
//!     from OTP; there is no curated carve-out. The frame bytes are captured as
//!     an INPUT, not an assertion -- DREAM links its own libzstd, whose framing
//!     differs, so the consuming test asserts that DREAM decompresses OTP's
//!     frame and reads the same header out of it. `verify_zstd_oracle` is wired
//!     into `gen-all-oracles` in verify-only mode.
//!
//! Both bif and interp render canonical numeric term notation via the shared
//! `compile_term_formatter` (`dream_oracle_fmt:fmt/1`) rather than `~p`, so
//! binaries / lists are byte-stable and UTF-8-safe (see that fn for why).
//!
//! Spot-check generators (drive OTP over a representative subset to confirm the
//! pinned toolchain still produces the committed shapes, but do NOT rewrite the
//! file -- the per-entry values remain hand-captured with OTP citations):
//!   pg, logger.
//!
//!   Genuine entanglement reasons (not "we haven't gotten to it"):
//!   - `pg`, `logger`: require live OTP application state (gen_server / pg
//!     scopes / kernel) that is not reconstructable from a per-entry headless
//!     expression. Remain spot-check by design.
//!
//! Hand-curated (no spot-check generator; conformance via integration tests):
//!   - dreamvm-distribution / dreamvm-node -- live-node round-trip; handshake
//!     nonces are non-reproducible (the canonical `curated` carve-out case).
//!
//! When converting a spot-check generator to a full regenerator, follow the
//! asn1 / exception shape: a `build_<name>_oracle_toml` that drives OTP and
//! renders the TOML in memory, a writing `gen_*` wrapper, and a read-only
//! `verify_*` wrapper that `gen-all-oracles` calls so the sweep stays clean.

mod all;
mod application;
mod asn1;
mod bif;
mod code_server;
mod counters;
mod crypto;
mod distribution;
mod ets;
mod gc;
mod interp;
mod jiffy;
mod lists;
mod loader;
mod logger;
mod maps;
mod messaging;
mod persistent_term;
mod pg;
mod process;
mod trace;
mod zlib;
mod zstd;

pub use all::gen_all_oracles;
pub use application::gen_application_oracle;
pub(crate) use application::verify_application_oracle;
pub use asn1::gen_asn1_oracle;
pub(crate) use asn1::verify_asn1_oracle;
pub use bif::gen_bif_oracle;
pub(crate) use bif::verify_bif_oracle;
pub use code_server::gen_code_server_oracle;
pub(crate) use code_server::verify_code_server_oracle;
pub use counters::gen_counters_oracle;
pub(crate) use counters::verify_counters_oracle;
pub use crypto::gen_crypto_oracle;
pub(crate) use crypto::verify_crypto_oracle;
pub use distribution::gen_distribution_oracle;
pub use ets::gen_ets_oracle;
pub(crate) use ets::verify_ets_oracle;
pub use gc::gen_gc_oracle;
pub(crate) use gc::verify_gc_oracle;
pub use interp::gen_interp_oracle;
pub(crate) use interp::verify_interp_oracle;
pub use jiffy::gen_jiffy_oracle;
pub(crate) use jiffy::verify_jiffy_oracle;
pub use lists::gen_lists_oracle;
pub(crate) use lists::verify_lists_oracle;
pub use loader::gen_loader_oracle;
pub(crate) use loader::verify_loader_oracle;
pub use logger::gen_logger_oracle;
pub use maps::gen_maps_oracle;
pub(crate) use maps::verify_maps_oracle;
pub use messaging::gen_messaging_oracle;
pub(crate) use messaging::verify_messaging_oracle;
pub use persistent_term::gen_persistent_term_oracle;
pub(crate) use persistent_term::verify_persistent_term_oracle;
pub use pg::gen_pg_oracle;
pub use process::gen_process_oracle;
pub(crate) use process::verify_process_oracle;
pub use trace::{check_trace_oracle, gen_trace_oracle};
pub use zlib::gen_zlib_oracle;
pub(crate) use zlib::verify_zlib_oracle;
pub use zstd::gen_zstd_oracle;
pub(crate) use zstd::verify_zstd_oracle;

use std::path::Path;
use std::process::Command;

use crate::workspace::workspace_root;

/// Compile the `dream_oracle_fmt` canonical term formatter into a fresh temp
/// dir and return the dir (kept alive by the caller; auto-removed on drop). The
/// caller adds the dir to `erl`'s code path (`-pa`) and calls
/// `dream_oracle_fmt:fmt/1` to render a term in canonical numeric notation.
///
/// # Why not `~p`
///
/// OTP's `~p` (and `~w`) apply a printable-string heuristic to binaries and
/// lists: a binary OTP deems "printable" renders as `<<"...">>` and a list of
/// printable codepoints renders as a quoted string. Two problems for a
/// byte-stable oracle:
///
///   1. A binary byte > 127 inside `<<"...">>` is emitted as a raw Latin-1
///      byte, which is not valid UTF-8 and is mangled when the transcript is
///      read back as text.
///   2. The committed oracles use canonical *numeric* term notation
///      (`<<255>>`, `[1,2,3]`) everywhere, so the string heuristic would also
///      churn the file purely cosmetically.
///
/// `dream_oracle_fmt:fmt/1` renders every binary as numeric bytes (with a
/// trailing `N:Bits` segment for a sub-byte tail), and recursively formats
/// tuples, maps, and lists, deferring only scalar terms to `~p`. The result is
/// the canonical notation the DREAM-side `parse_term_notation` consumes.
///
/// Shared by the interp and BIF oracle regenerators (both author term values
/// from OTP output -- ADR 0008 amendment).
pub(crate) fn mise_in_workspace(workspace_root: &Path) -> Command {
    let mut cmd = Command::new("mise");
    cmd.current_dir(workspace_root);
    cmd
}

pub(crate) fn verify_resolved_otp_version(workspace_root: &Path) -> Result<String, String> {
    let pinned = read_pinned_otp_version(workspace_root)?;
    let out = mise_in_workspace(workspace_root)
        .args([
            "exec",
            "--",
            "erl",
            "-noshell",
            "-eval",
            "{ok,B}=file:read_file(filename:join([code:root_dir(),\"releases\",erlang:system_info(otp_release),\"OTP_VERSION\"])),io:put_chars(string:trim(B)),halt().",
        ])
        .output()
        .map_err(|e| format!("spawning erl to verify OTP_VERSION: {e}"))?;

    if !out.status.success() {
        return Err(format!(
            "erl failed querying live OTP_VERSION (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    let actual = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if actual != pinned {
        return Err(format!(
            "resolved erl OTP_VERSION {actual:?} does not match mise.toml pin {pinned:?}"
        ));
    }

    Ok(actual)
}

pub(crate) fn compile_term_formatter(
    workspace_root: &Path,
) -> Result<&'static tempfile::TempDir, String> {
    static CACHED: std::sync::OnceLock<Result<tempfile::TempDir, String>> =
        std::sync::OnceLock::new();
    CACHED
        .get_or_init(|| {
            const FORMATTER_SRC: &str = r##"-module(dream_oracle_fmt).
-export([fmt/1]).
fmt(T) -> lists:flatten(f(T)).
f(B) when is_bitstring(B) ->
  Sz = bit_size(B), Full = Sz div 8,
  <<Bytes:Full/binary, Rest/bitstring>> = B,
  Head = [integer_to_list(X) || <<X:8>> <= Bytes],
  Tail = case bit_size(Rest) of
           0 -> [];
           RB -> <<RV:RB>> = Rest, [io_lib:format("~w:~w", [RV, RB])]
         end,
  ["<<", lists:join(",", Head ++ Tail), ">>"];
f(T) when is_tuple(T) ->
  ["{", lists:join(",", [f(E) || E <- tuple_to_list(T)]), "}"];
f(M) when is_map(M) ->
  Pairs = maps:to_list(M),
  ["#{", lists:join(",", [[f(K), "=>", f(V)] || {K,V} <- Pairs]), "}"];
f(L) when is_list(L) -> fmt_list(L, []);
f(T) -> io_lib:format("~p", [T]).
fmt_list([], Acc) -> ["[", lists:join(",", lists:reverse(Acc)), "]"];
fmt_list([H|T], Acc) when is_list(T); T =:= [] -> fmt_list(T, [f(H)|Acc]);
fmt_list([H|T], Acc) ->
  ["[", lists:join(",", lists:reverse([f(H)|Acc])), "|", f(T), "]"].
"##;

            let dir = tempfile::Builder::new()
                .prefix("dream-oracle-fmt-")
                .tempdir()
                .map_err(|e| format!("creating temp dir for the oracle formatter: {e}"))?;
            let src_path = dir.path().join("dream_oracle_fmt.erl");
            std::fs::write(&src_path, FORMATTER_SRC)
                .map_err(|e| format!("writing the oracle formatter source: {e}"))?;

            let out = mise_in_workspace(workspace_root)
                .args([
                    "exec",
                    "--",
                    "erlc",
                    "-o",
                    &dir.path().display().to_string(),
                    &src_path.display().to_string(),
                ])
                .output()
                .map_err(|e| format!("spawning erlc for the oracle formatter: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "erlc failed compiling the oracle formatter (exit {}):\n{}",
                    out.status.code().unwrap_or(-1),
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }

            Ok(dir)
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// True if `mise` is on PATH and functional in the workspace.
///
/// A plain `mise exec -- erlc` with no source args exits non-zero but the
/// spawn itself succeeds if mise is installed. `is_ok()` on the status result
/// checks only that the OS could launch the process, not the exit code.
pub(crate) fn mise_available(workspace_root: &Path) -> bool {
    mise_in_workspace(workspace_root)
        .args(["exec", "--", "erlc"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok()
}

/// Verify that mise is available on PATH and that the resolved live OTP matches
/// the pinned `mise.toml` version.
pub(crate) fn verify_pinned_otp(workspace_root: &Path) -> Result<String, String> {
    if !mise_available(workspace_root) {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }
    verify_resolved_otp_version(workspace_root)
}

/// Standard toolchain check for oracle generators. Resolves the workspace root
/// and confirms the pinned OTP toolchain is active.
pub(crate) fn oracle_toolchain_preamble() -> Result<(std::path::PathBuf, String), String> {
    let workspace_root = workspace_root()?;
    let otp_version = verify_pinned_otp(&workspace_root)?;
    Ok((workspace_root, otp_version))
}

/// Standard oracle generation preamble: verifies the pinned toolchain and reads
/// the committed oracle file relative to the workspace root.
pub(crate) fn read_oracle_preamble(
    oracle_rel: impl AsRef<Path>,
) -> Result<(std::path::PathBuf, String, String), String> {
    let (workspace_root, otp_version) = oracle_toolchain_preamble()?;
    let oracle_path = workspace_root.join(oracle_rel);
    let committed = std::fs::read_to_string(&oracle_path)
        .map_err(|e| format!("reading committed {}: {e}", oracle_path.display()))?;
    Ok((workspace_root, otp_version, committed))
}

/// Write regenerated oracle output to disk and emit the standard progress report.
pub(crate) fn write_oracle_output(
    subcommand: &str,
    oracle_rel: impl AsRef<Path>,
    content: &str,
    otp_version: &str,
    summary: &str,
) -> Result<(), String> {
    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(oracle_rel);
    std::fs::write(&oracle_path, content)
        .map_err(|e| format!("writing {}: {e}", oracle_path.display()))?;
    eprintln!(
        "{subcommand}: regenerated {} from OTP {otp_version} ({summary})",
        oracle_path.display(),
    );
    Ok(())
}

/// Verify that the regenerated oracle matches the committed file byte-for-byte
/// without modifying the file. Emits a progress message on match or returns an
/// error describing the drift with instructions to run the refresh subcommand.
pub(crate) fn verify_oracle_output(
    subcommand: &str,
    oracle_label: &str,
    oracle_rel: impl AsRef<Path>,
    regenerated: &str,
    otp_version: &str,
) -> Result<(), String> {
    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(oracle_rel);
    let committed = std::fs::read_to_string(&oracle_path)
        .map_err(|e| format!("reading committed {}: {e}", oracle_path.display()))?;

    if committed == regenerated {
        eprintln!(
            "{subcommand} (verify): {} matches OTP {otp_version} -- ok",
            oracle_path.display(),
        );
        Ok(())
    } else {
        Err(format!(
            "{oracle_label} oracle drift: regenerating from OTP {otp_version} produces a \
             file that differs from the committed {}. Run `cargo xtask \
             {subcommand}` to refresh it, then review the diff (ADR 0008).",
            oracle_path.display(),
        ))
    }
}

/// Escape a captured term for embedding in a double-quoted TOML basic string.
pub(crate) fn toml_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Re-emit a committed oracle file, substituting each driveable entry's
/// named field with OTP's authored output. The header, comment blocks, entry
/// skeletons, and curated entries are read through verbatim, so a no-op
/// regeneration is byte-stable except for lines authored from OTP.
///
/// Entries are matched to their OTP capture by *position* (not name): the
/// n-th `name = "` line in `committed` belongs to `entries[n]`.
pub(crate) fn render_field_values<'a, E: 'a>(
    committed: &str,
    entries: &'a [E],
    name: impl Fn(&'a E) -> &'a str,
    curated: impl Fn(&E) -> bool,
    field_name: &str,
    captured: &std::collections::HashMap<usize, String>,
) -> Result<String, String> {
    let mut out = String::with_capacity(committed.len());
    // The index of the entry whose block we are currently inside.
    // `None` until the first `name = ` line; each `name = ` advances.
    let mut cur_idx: Option<usize> = None;
    let field_prefix = format!("{field_name} = ");

    for line in committed.lines() {
        let trimmed = line.trim_start();

        if trimmed.starts_with("name = \"") {
            cur_idx = Some(cur_idx.map_or(0, |i| i + 1));
        }

        if let Some(idx) = cur_idx
            && let Some(entry) = entries.get(idx)
            && !curated(entry)
            && trimmed.starts_with(&field_prefix)
        {
            let value = captured.get(&idx).ok_or_else(|| {
                format!("entry {:?}: no OTP capture for {field_name}", name(entry))
            })?;
            out.push_str(&format!("{field_name} = \"{}\"\n", toml_escape(value)));
            continue;
        }

        out.push_str(line);
        out.push('\n');
    }

    Ok(out)
}

/// Re-emit a committed oracle file, substituting each driveable entry's
/// `expected_value` with OTP's authored output. The header, comment blocks,
/// entry skeletons, and curated entries are read through verbatim, so a no-op
/// regeneration is byte-stable except for value lines authored from OTP.
///
/// Entries are matched to their OTP capture by *position* (not name): the
/// n-th `name = "` line in `committed` belongs to `entries[n]`.
pub(crate) fn render_expected_values<'a, E: 'a>(
    committed: &str,
    entries: &'a [E],
    name: impl Fn(&'a E) -> &'a str,
    curated: impl Fn(&E) -> bool,
    captured: &std::collections::HashMap<usize, String>,
) -> Result<String, String> {
    render_field_values(
        committed,
        entries,
        name,
        curated,
        "expected_value",
        captured,
    )
}

/// Parse the `[tools] erlang = "X.Y"` line from `mise.toml` in the workspace
/// root and return the version string (e.g. `"28.3"`).
///
/// Uses a minimal regex-free parse: look for a line matching
/// `erlang = "<version>"` in the `[tools]` section.
pub(crate) fn read_pinned_otp_version(workspace_root: &Path) -> Result<String, String> {
    let mise_path = workspace_root.join("mise.toml");
    let text = std::fs::read_to_string(&mise_path)
        .map_err(|e| format!("reading {}: {e}", mise_path.display()))?;

    // Parse via toml crate: look for tools.erlang.
    let value: toml::Value =
        toml::from_str(&text).map_err(|e| format!("parsing {}: {e}", mise_path.display()))?;

    value
        .get("tools")
        .and_then(|t| t.get("erlang"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| {
            format!(
                "could not find [tools] erlang = \"...\" in {}",
                mise_path.display()
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_formatter_recurses_through_maps() {
        let root = workspace_root().expect("workspace root");
        let formatter = compile_term_formatter(&root).expect("compile canonical formatter");
        let output = mise_in_workspace(&root)
            .args(["exec", "--", "erl", "-noshell", "-pa"])
            .arg(formatter.path())
            .args([
                "-eval",
                "io:format(\"~s\", [dream_oracle_fmt:fmt(#{outer => [<<65>>, <<5:3>>]})]), halt().",
            ])
            .output()
            .expect("run canonical formatter under pinned OTP");
        assert!(
            output.status.success(),
            "formatter probe failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let rendered = String::from_utf8(output.stdout).expect("formatter output is UTF-8");
        assert_eq!(rendered, "#{outer=>[<<65>>,<<5:3>>]}");
        dreamvm_test_harness::parse_term_notation(&rendered)
            .expect("canonical nested map and partial-bit output must round-trip");
    }

    #[test]
    fn verify_resolved_otp_version_matches_pin() {
        let root = workspace_root().expect("workspace root");
        if mise_available(&root) {
            let version = verify_resolved_otp_version(&root).expect("verify resolved OTP version");
            assert!(!version.is_empty());
        }
    }
}
