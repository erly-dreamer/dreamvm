#!/usr/bin/env bash
#
# perf-nif.sh -- B7 cross-VM throughput REPORT rig for the re-authored NIF
# surfaces (crypto / jiffy / zstd), DREAM vs C BEAM. The NIF companion to
# perf-subsystems.sh: same `erl -noshell -eval` front door, same boot-
# subtracted hardware counters, same answer-gated-differential discipline.
#
# WHAT THIS IS
#   The v0.7 NIF track re-authored crypto, jiffy and zstd as native Rust
#   surfaces with exhaustive CORRECTNESS oracles but no THROUGHPUT floor vs the
#   C NIFs they replace. A ported surface grossly slower than its C NIF is a
#   no-surprises violation on any workload using it (backlog "NIF-surface perf
#   floor", ADR 0023). This rig measures each surface end to end through BOTH
#   VMs and reports the ratio; it GATES nothing -- verdict adjudication lives in
#   the run doc (docs/perf/runs/nif-perf-floor-*.md).
#
#   Each row drives both VMs through the SAME `nif_perf.beam` (compiled fresh
#   from scripts/perf-rigs/nif_perf.erl by the pinned erlc, so both VMs execute
#   identical bytecode) with the SAME entry + args, printing one comparable
#   answer (a fold that any conforming impl reproduces) so every row is also a
#   mini-differential. Each VM's boot-only counters are subtracted per-metric.
#
#   DESIGN BUDGETS (nif-abi.md "B7 budgets"): crypto within 1.5x of the C NIF,
#   jiffy within 2x. zstd is a CAPABILITY lever (nif-abi.md "Attribution"), not
#   a ratio lever -- reported, no budget. The verdict column prints
#   within-guidance / NEEDS-A-LANE / GROSSLY-OFF against those budgets.
#
# THE crypto / zstd ROWS ARE SELF-CONTAINED
#   crypto ships in both VMs; zstd is OTP stdlib (DREAM implements its `-nifs`
#   leaves natively). Both rows need no provisioning.
#
# THE jiffy ROW NEEDS A PROVISIONED ORACLE
#   jiffy is a hex package, not OTP stdlib. DREAM answers jiffy:encode/decode
#   natively from its BIF table (no beam), but the OTP side needs the real
#   jiffy 2.0.1 beam + its C NIF. Provision it ONCE (network + a C toolchain):
#
#     mkdir -p ~/.cache/dream-nif-perf/jiffy_build && cd $_
#     printf '{deps,[{jiffy,"2.0.1"}]}.\n' > rebar.config
#     PATH="$(mise where erlang)/bin:$PATH" rebar3 compile
#
#   The row auto-detects the build at $JIFFY_EBIN (default below) and SKIPS with
#   this note if it is absent. jiffy 2.0.1 is the version DREAM's surface
#   matches byte-for-byte; a different version can shift the differential.
#   Honesty note: the OTP side pays a one-time jiffy-NIF dlopen inside the
#   workload (DREAM does not); it is a fixed cost amortised over JIFFY_ITERS and
#   negligible at the default count. See the run doc.
#
# USAGE
#   scripts/perf-nif.sh
#   REPEAT=7 scripts/perf-nif.sh
#   DREAM_CLI_BIN=/path/dreamvm scripts/perf-nif.sh
#   HASH_ITERS=400 ZSTD_ITERS=200 ... (per-row size overrides, see below)
#   JIFFY_EBIN=/path/to/jiffy/ebin scripts/perf-nif.sh
#
# EXIT STATUS
#   0 all runnable rows matched answers; 1 a correctness mismatch or a failed
#   run (the row is reported, the sweep continues).

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

DREAM_CLI_BIN="${DREAM_CLI_BIN:-$ROOT/target/release/dreamvm}"
REPEAT="${REPEAT:-5}"

# Resolve the pinned OTP install through mise (see perf-subsystems.sh); a
# hardcoded version path survives an OTP bump and reports stale provenance.
MISE_OTP="$(mise where erlang 2>/dev/null)"
ERL="$MISE_OTP/bin/erl"
ERLC="$MISE_OTP/bin/erlc"

JIFFY_EBIN="${JIFFY_EBIN:-$HOME/.cache/dream-nif-perf/jiffy_build/_build/default/lib/jiffy/ebin}"

EVENTS="task-clock:u,cycles:u,instructions:u"

RIG_SRC="$ROOT/scripts/perf-rigs/nif_perf.erl"

# Per-row sizes (env-overridable). Sized to clear the boot floor; the rig
# prints each row's boot share and flags a boot-dominated row.
# Iter counts are sized so BOTH VMs clear their ~0.7-0.8B-instruction boot
# floor on every row (boot share < ~20%); the DREAM binary boots a bundled OTP
# node, so the floor is high. AEAD is the slow surface, so OTP needs many iters
# to clear boot there -- that row dominates the run time.
HASH_SIZE="${HASH_SIZE:-1048576}"    # crypto:hash payload bytes (design: 1MiB)
HASH_ITERS="${HASH_ITERS:-1200}"
AEAD_SIZE="${AEAD_SIZE:-1048576}"    # aes_256_gcm payload bytes (encrypt+decrypt)
AEAD_ITERS="${AEAD_ITERS:-1500}"
JIFFY_DOCREPS="${JIFFY_DOCREPS:-200}"  # records in the JSON doc (~23 KB encoded)
JIFFY_ITERS="${JIFFY_ITERS:-1500}"
ZSTD_SIZE="${ZSTD_SIZE:-1048576}"    # zstd payload bytes (compress+decompress)
ZSTD_ITERS="${ZSTD_ITERS:-800}"

[[ -x "$DREAM_CLI_BIN" ]] || { echo "error: DREAM binary not found at $DREAM_CLI_BIN" >&2; exit 1; }
[[ -n "$MISE_OTP" && -x "$ERL" ]] || { echo "error: pinned mise erlang not found (mise where erlang -> '$MISE_OTP'); run 'mise install'" >&2; exit 1; }
[[ -x "$ERLC" ]] || { echo "error: pinned mise erlc not found at $ERLC; run 'mise install'" >&2; exit 1; }
[[ -f "$RIG_SRC" ]] || { echo "error: rig source not found at $RIG_SRC" >&2; exit 1; }
command -v perf >/dev/null || { echo "error: perf not available" >&2; exit 1; }

fail=0
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# Compile the rig once with the pinned erlc; both VMs load this same beam.
BEAMDIR="$tmp/beam"
mkdir -p "$BEAMDIR"
( cd "$BEAMDIR" && ERL_FLAGS= ERL_AFLAGS= "$ERLC" +deterministic "$RIG_SRC" ) \
    || { echo "error: erlc could not compile the rig" >&2; exit 1; }

# jiffy oracle availability.
JIFFY_PA=""
if [[ -f "$JIFFY_EBIN/jiffy.beam" ]]; then
    JIFFY_PA="-pa $JIFFY_EBIN"
fi

run_counters() { # <outfile> -- <cmd...>
    local out="$1"; shift
    perf stat -x, -r "$REPEAT" -e "$EVENTS" -o "$out" -- "$@" >/dev/null 2>&1
}

counter() { # <file> <event-prefix>
    # Hybrid CPUs (separate cpu_core/cpu_atom PMUs) emit one row per PMU
    # for the same logical event; sum the numeric rows and skip
    # "<not counted>" so the total is scheduling-independent.
    awk -F, -v ev="$2" '
        $3 ~ ev && $1 ~ /^[0-9]/ { s += $1; found = 1 }
        END {
            if (!found) exit 1
            if (s == int(s)) printf "%.0f\n", s
            else printf "%.2f\n", s
        }' "$1"
}

# --- per-S boot baselines --------------------------------------------------
declare -A DBI DBC CBI CBC
S_LEVELS="1"
echo "boot baselines per +S level (subtracted from same-S rows):"
for s in $S_LEVELS; do
    run_counters "$tmp/dboot_$s" "$DREAM_CLI_BIN" erl +S "$s" -noshell -eval 'halt(0).'
    run_counters "$tmp/cboot_$s" "$ERL" +S "$s" +sbwt none -noshell -eval 'halt(0).'
    DBI[$s]="$(counter "$tmp/dboot_$s" instructions)"
    DBC[$s]="$(counter "$tmp/dboot_$s" cycles)"
    CBI[$s]="$(counter "$tmp/cboot_$s" instructions)"
    CBC[$s]="$(counter "$tmp/cboot_$s" cycles)"
    printf '  +S%-2s DREAM %14s ins %14s cyc | C BEAM %14s ins %14s cyc\n' \
        "$s" "${DBI[$s]}" "${DBC[$s]}" "${CBI[$s]}" "${CBC[$s]}"
done
echo

printf '%-22s | %-6s | %12s | %12s | %8s | %-16s | %s\n' \
    "surface @ +S" metric DREAM "C BEAM" ratio "verdict (budget)" "boot-share D/C"
echo "--------------------------------------------------------------------------------------------------------------"

# row <name> <s> <expr> <budget> <otp-extra-pa>
#   budget: the B7 ratio budget (1.5 crypto, 2.0 jiffy); 0 = report-only (zstd).
#   otp-extra-pa: extra `-pa` for the OTP run only (jiffy's real beam+NIF).
row() {
    local name="$1" s="$2" expr="$3" budget="$4" otp_pa="${5:-}"
    local d_out="$tmp/${name}_d" c_out="$tmp/${name}_c"

    local d_ans c_ans
    d_ans="$(timeout 180 "$DREAM_CLI_BIN" erl +S "$s" -noshell -pa "$BEAMDIR" -eval "$expr" 2>/dev/null | tail -1)" || d_ans="DREAM-RUN-FAILED"
    c_ans="$(timeout 180 "$ERL" +S "$s" +sbwt none -noshell -pa "$BEAMDIR" $otp_pa -eval "$expr" 2>/dev/null | tail -1)" || c_ans="OTP-RUN-FAILED"
    if [[ -z "$d_ans" || "$d_ans" != "$c_ans" ]]; then
        echo "$name @ +S$s: CORRECTNESS MISMATCH dream='$d_ans' otp='$c_ans' -- row skipped"
        fail=1
        return
    fi

    run_counters "$d_out" "$DREAM_CLI_BIN" erl +S "$s" -noshell -pa "$BEAMDIR" -eval "$expr" \
        || { echo "$name @ +S$s: dream perf run failed"; fail=1; return; }
    run_counters "$c_out" "$ERL" +S "$s" +sbwt none -noshell -pa "$BEAMDIR" $otp_pa -eval "$expr" \
        || { echo "$name @ +S$s: otp perf run failed"; fail=1; return; }

    local d_i c_i d_c c_c
    d_i="$(counter "$d_out" instructions)"; c_i="$(counter "$c_out" instructions)"
    d_c="$(counter "$d_out" cycles)";       c_c="$(counter "$c_out" cycles)"

    awk -v n="$name @ +S$s" -v budget="$budget" \
        -v di="$d_i" -v ci="$c_i" -v dc="$d_c" -v cc="$c_c" \
        -v dbi="${DBI[$s]}" -v cbi="${CBI[$s]}" -v dbc="${DBC[$s]}" -v cbc="${CBC[$s]}" '
    function fmt(v) { return sprintf("%.3fB", v / 1e9) }
    function pct(b, t) { return sprintf("%.0f%%", 100 * b / t) }
    function verdict(r, bud) {
        if (bud <= 0) return "report-only"
        if (r <= bud) return sprintf("within %.1fx", bud)
        if (r <= 3 * bud) return sprintf("NEEDS-A-LANE >%.1fx", bud)
        return sprintf("GROSSLY-OFF >%.1fx", bud)
    }
    BEGIN {
        ndi = di - dbi; nci = ci - cbi; ndc = dc - dbc; ncc = cc - cbc
        if (nci <= 0 || ncc <= 0) {
            printf "%-22s | workload too small vs boot -- row not comparable\n", n
            exit
        }
        flag = ""
        if (dbi / di > 0.3 || cbi / ci > 0.3)
            flag = "  << boot-dominated, resize"
        r = ndi / nci
        printf "%-22s | %-6s | %12s | %12s | %8.2f | %-16s | %s / %s%s\n", \
            n, "ins", fmt(ndi), fmt(nci), r, verdict(r, budget), pct(dbi, di), pct(cbi, ci), flag
        printf "%-22s | %-6s | %12s | %12s | %8.2f | %-16s |\n", \
            "", "cyc", fmt(ndc), fmt(ncc), ndc / ncc, verdict(ndc / ncc, budget)
    }'
}

# --- row expressions -------------------------------------------------------
HASH_EXPR="io:format(\"~p~n\", [nif_perf:crypto_hash($HASH_SIZE, $HASH_ITERS)]), halt(0)."
AEAD_EXPR="io:format(\"~p~n\", [nif_perf:crypto_aead($AEAD_SIZE, $AEAD_ITERS)]), halt(0)."
JIFFY_ENCODE_EXPR="io:format(\"~p~n\", [nif_perf:jiffy_encode($JIFFY_DOCREPS, $JIFFY_ITERS)]), halt(0)."
JIFFY_DECODE_EXPR="io:format(\"~p~n\", [nif_perf:jiffy_decode($JIFFY_DOCREPS, $JIFFY_ITERS)]), halt(0)."
ZSTD_EXPR="io:format(\"~p~n\", [nif_perf:zstd_rt($ZSTD_SIZE, $ZSTD_ITERS)]), halt(0)."

# crypto: hash + AEAD, budget 1.5x.
row crypto_hash 1 "$HASH_EXPR" 1.5
row crypto_aead 1 "$AEAD_EXPR" 1.5
# jiffy: report encode and decode separately so a scaling gap in one direction
# cannot be hidden by the other. Both use the same ~23 KiB document by default.
if [[ -n "$JIFFY_PA" ]]; then
    row jiffy_encode 1 "$JIFFY_ENCODE_EXPR" 2.0 "$JIFFY_PA"
    row jiffy_decode 1 "$JIFFY_DECODE_EXPR" 2.0 "$JIFFY_PA"
else
    echo "jiffy encode/decode @ +S1: SKIPPED -- no OTP jiffy oracle at $JIFFY_EBIN (see header to provision)"
fi
# zstd: round-trip, report-only (capability lever, no ratio budget).
row zstd_rt 1 "$ZSTD_EXPR" 0

echo
echo "ratio = (DREAM - DREAM_boot@S) / (CBEAM - CBEAM_boot@S), lower is better."
echo "Read ins WITH cyc. OTP +sbwt none; DREAM default parking. REPEAT=$REPEAT."
echo "Budgets: crypto 1.5x, jiffy 2.0x (nif-abi.md); zstd report-only (capability lever)."

exit "$fail"
