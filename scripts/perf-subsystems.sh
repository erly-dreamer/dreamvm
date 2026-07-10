#!/usr/bin/env bash
#
# perf-subsystems.sh -- hardware-counter REPORT rig for the never-profiled
# subsystems (networking / TLS / binary-parse / zlib / ETF / timers /
# counters), DREAM vs C BEAM. The subsystem companion to perf-counters.sh
# (compute rows) and perf-daemon.sh (multi-scheduler process rows).
#
# WHAT THIS IS
#   Section B of docs/perf/zeek-distillation-2026-07-09.md lists twelve
#   subsystem measurement rows the harness never had an instrument for. This
#   rig builds the P1-P3 subset (rows 1-5, 10, 11). Each row drives BOTH VMs
#   through their `erl -noshell -eval` front door with the SAME eval string,
#   printing one comparable answer (byte counts, checksums, term equality) so
#   every row is also a mini-differential. Each VM's boot-only counters are
#   subtracted per-metric so the ratio is over the workload, not the boot.
#
#   REPORT rig: it prints instructions:u / cycles:u ratios and the boot share;
#   verdict classification lives in the run doc (docs/perf/runs/). instructions
#   is the load-robust signal (~0.02% under load); read it WITH cycles.
#
# CROSS-VM COMPARABILITY RULES (docs/perf/ideal/README.md)
#   - OTP runs `+S N +sbwt none` (busy-wait off; unpinned busy-wait inflates
#     OTP cycles). DREAM runs its default config (idle workers park).
#   - Boot subtraction per (VM, +S level); counters subtract linearly.
#   - Keep a row's workload well above its boot instructions or the
#     subtraction noise dominates; the rig prints the boot share and flags a
#     boot-dominated row instead of silently reporting a bad ratio.
#
#   NETWORKING SIZING: the socket + TLS rows stream a bulk one-directional flow
#   over ONE connection, sized by BYTES-PER-PACKET at COUNT <= 50. The old
#   pipeline-depth ceiling (the boot-eval driver deadlocking past ~60-70
#   frames, task #32's eval-path residual) is GONE -- the #48 wedge fix
#   removed it (probed 2026-07-10: COUNT=200 and COUNT=500 run clean through
#   `dream erl -eval`). COUNT=50 is kept as the ROW DEFINITION for
#   comparability with the recorded baselines; COUNT-based growth (a
#   many-small-frames per-frame-overhead row) is now an available rig
#   extension. History: docs/perf/runs/socket-bulk-levers-2026-07-10.md.
#
# USAGE
#   scripts/perf-subsystems.sh                      # default row set
#   REPEAT=7 scripts/perf-subsystems.sh
#   DREAM_CLI_BIN=/path/dreamvm scripts/perf-subsystems.sh
#   SOCK_COUNT=40 ETF_ITERS=2000 ... (per-row size overrides, see below)
#
# EXIT STATUS
#   0 all rows ran with matching answers; 1 a correctness mismatch or a failed
#   run (the row is reported, the sweep continues).

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

DREAM_CLI_BIN="${DREAM_CLI_BIN:-$ROOT/target/release/dreamvm}"
REPEAT="${REPEAT:-5}"
FIXTURES="$ROOT/crates/dreamvm-test-fixtures/fixtures"

MISE_OTP="$HOME/.local/share/mise/installs/erlang/29.0.1"
ERL="$MISE_OTP/bin/erl"

EVENTS="task-clock:u,cycles:u,instructions:u"

# Per-row sizes (env-overridable). Defaults chosen to clear the boot floor
# where the subsystem allows it; resized 2026-07-10 after the wave-4b/5
# batch made most rows fast enough that the old sizes went boot-dominated
# (the rig's own flag). Target: OTP-side net compute >= ~3x its boot
# (share <= ~25%).
# Networking bulk sizing: bytes-per-packet at COUNT <= 50 (the row
# definition; the old pipeline-depth ceiling is gone -- header note).
SOCK_PKTSIZE="${SOCK_PKTSIZE:-1200000}" # bytes per packet (50 x ~1.2 MB = 60 MiB)
SOCK_COUNT="${SOCK_COUNT:-50}"          # frames in the single connection (<= 50)
# TLS row at 768 KiB: the close(2)-RST truncation (unread TLS 1.3
# NewSessionTicket in a write-only client's RX) is FIXED by
# drain-before-close (tls-bulk-record-drop-fix-2026-07-11.md); 30/30
# byte-exact at this size, DREAM faster (0.51 ins).
TLS_PKTSIZE="${TLS_PKTSIZE:-786432}"    # bytes per ssl:send (40 x 768 KiB = 30 MiB)
TLS_COUNT="${TLS_COUNT:-40}"            # records in the single connection (<= 50)
BINPARSE_BYTES="${BINPARSE_BYTES:-1048576}"
BINPARSE_ITERS="${BINPARSE_ITERS:-200}"
ZLIB_BYTES="${ZLIB_BYTES:-262144}"
ZLIB_CHUNK="${ZLIB_CHUNK:-16384}"
ZLIB_ITERS="${ZLIB_ITERS:-80}"
ETF_ITERS="${ETF_ITERS:-500}"
# TIMER_N held at 200000: the subsys_timers fixture's DELAY_MS=300
# determinism margin assumes arming N timers + building the Refs list +
# lists:split beats 300ms. At 400000 DREAM misses it (row mismatches with
# Cancelled=0) because its compiled timer+list-build path is ~2.2-2.6x OTP
# -- a pure instruction-count / interp-overhead gap, NOT blocking (0 context
# switches, wall tracks instructions; see the #57 re-size in
# docs/perf/runs/timer-insertion-blocking-2026-07-11.md). Grow only after the
# generic boxed-term-churn / interp cost narrows (tasks #40 / #59) or with a
# DELAY_MS-scaled fixture regen.
TIMER_N="${TIMER_N:-200000}"
COUNTER_WORKERS="${COUNTER_WORKERS:-4}"
COUNTER_PER="${COUNTER_PER:-3000000}"

[[ -x "$DREAM_CLI_BIN" ]] || { echo "error: DREAM binary not found at $DREAM_CLI_BIN" >&2; exit 1; }
[[ -x "$ERL" ]] || { echo "error: mise OTP 29.0.1 erl not found at $ERL" >&2; exit 1; }
command -v perf >/dev/null || { echo "error: perf not available" >&2; exit 1; }
command -v openssl >/dev/null || { echo "error: openssl not available (needed for the TLS row cert)" >&2; exit 1; }

fail=0
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# A throwaway self-signed cert for the TLS row, minted once per rig run. Not
# committed, removed with $tmp on exit. RSA-2048 loads on both OTP's ssl and
# DREAM's rustls-backed listener.
CERT="$tmp/cert.pem"
KEY="$tmp/key.pem"
openssl req -x509 -newkey rsa:2048 -keyout "$KEY" -out "$CERT" -days 2 -nodes \
    -subj "/CN=localhost" >/dev/null 2>&1 \
    || { echo "error: openssl could not mint the TLS cert" >&2; exit 1; }

run_counters() { # <outfile> -- <cmd...>
    local out="$1"; shift
    perf stat -x, -r "$REPEAT" -e "$EVENTS" -o "$out" -- "$@" >/dev/null 2>&1
}

counter() { # <file> <event-prefix>
    awk -F, -v ev="$2" '$3 ~ ev { print $1; exit }' "$1"
}

dream_eval() { # <s> <expr>
    timeout 120 "$DREAM_CLI_BIN" erl +S "$1" -noshell -pa "$FIXTURES" -eval "$2"
}

otp_eval() { # <s> <expr>
    timeout 120 "$ERL" +S "$1" +sbwt none -noshell -pa "$FIXTURES" -eval "$2"
}

# --- per-S boot baselines --------------------------------------------------
declare -A DBI DBC CBI CBC
S_LEVELS="1 4"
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

printf '%-22s | %-6s | %12s | %12s | %10s | %s\n' \
    "row @ +S" metric DREAM "C BEAM" ratio "boot-share D/C"
echo "------------------------------------------------------------------------------------------"

# row <name> <s> <expr-that-prints-one-answer-and-halts>
row() {
    local name="$1" s="$2" expr="$3"
    local d_out="$tmp/${name}_d" c_out="$tmp/${name}_c"

    local d_ans c_ans
    d_ans="$(dream_eval "$s" "$expr" 2>/dev/null | tail -1)" || d_ans="DREAM-RUN-FAILED"
    c_ans="$(otp_eval "$s" "$expr" 2>/dev/null | tail -1)" || c_ans="OTP-RUN-FAILED"
    if [[ -z "$d_ans" || "$d_ans" != "$c_ans" ]]; then
        echo "$name @ +S$s: CORRECTNESS MISMATCH dream='$d_ans' otp='$c_ans' -- row skipped"
        fail=1
        return
    fi

    run_counters "$d_out" "$DREAM_CLI_BIN" erl +S "$s" -noshell \
        -pa "$FIXTURES" -eval "$expr" \
        || { echo "$name @ +S$s: dream perf run failed"; fail=1; return; }
    run_counters "$c_out" "$ERL" +S "$s" +sbwt none -noshell \
        -pa "$FIXTURES" -eval "$expr" \
        || { echo "$name @ +S$s: otp perf run failed"; fail=1; return; }

    local d_i c_i d_c c_c
    d_i="$(counter "$d_out" instructions)"; c_i="$(counter "$c_out" instructions)"
    d_c="$(counter "$d_out" cycles)";       c_c="$(counter "$c_out" cycles)"

    awk -v n="$name @ +S$s" \
        -v di="$d_i" -v ci="$c_i" -v dc="$d_c" -v cc="$c_c" \
        -v dbi="${DBI[$s]}" -v cbi="${CBI[$s]}" -v dbc="${DBC[$s]}" -v cbc="${CBC[$s]}" '
    function fmt(v) { return sprintf("%.3fB", v / 1e9) }
    function pct(b, t) { return sprintf("%.0f%%", 100 * b / t) }
    BEGIN {
        ndi = di - dbi; nci = ci - cbi; ndc = dc - dbc; ncc = cc - cbc
        if (nci <= 0 || ncc <= 0) {
            printf "%-22s | workload too small vs boot -- row not comparable\n", n
            exit
        }
        flag = ""
        if (dbi / di > 0.3 || cbi / ci > 0.3)
            flag = "  << boot-dominated, resize"
        printf "%-22s | %-6s | %12s | %12s | %10.2f | %s / %s%s\n", \
            n, "ins", fmt(ndi), fmt(nci), ndi / nci, pct(dbi, di), pct(cbi, ci), flag
        printf "%-22s | %-6s | %12s | %12s | %10.2f |\n", \
            "", "cyc", fmt(ndc), fmt(ncc), ndc / ncc
    }'
}

# --- row expressions -------------------------------------------------------
SOCK_BIN_EXPR="io:format(\"~p~n\", [subsys_socket:run(passive, binary, 4, $SOCK_PKTSIZE, $SOCK_COUNT)]), halt(0)."
SOCK_LIST_EXPR="io:format(\"~p~n\", [subsys_socket:run(passive, list, 4, $SOCK_PKTSIZE, $SOCK_COUNT)]), halt(0)."
TLS_EXPR="io:format(\"~p~n\", [subsys_tls:run(passive, \"$CERT\", \"$KEY\", $TLS_PKTSIZE, $TLS_COUNT)]), halt(0)."
BINPARSE_EXPR="io:format(\"~p~n\", [subsys_binparse:run($BINPARSE_BYTES, $BINPARSE_ITERS)]), halt(0)."
ZLIB_EXPR="io:format(\"~p~n\", [subsys_zlib:run($ZLIB_BYTES, $ZLIB_CHUNK, $ZLIB_ITERS)]), halt(0)."
ETF_EXPR="io:format(\"~p~n\", [subsys_etf:run($ETF_ITERS)]), halt(0)."
TIMER_EXPR="io:format(\"~p~n\", [subsys_timers:run($TIMER_N)]), halt(0)."
COUNTER_EXPR="io:format(\"~p~n\", [subsys_counters:run($COUNTER_WORKERS, $COUNTER_PER)]), halt(0)."

# P1: networking -- bulk stream over one connection (COUNT <= 50 is the row
# definition, not a ceiling; see the header NETWORKING SIZING note).
row socket_recv_binary 1 "$SOCK_BIN_EXPR"
row socket_recv_list   1 "$SOCK_LIST_EXPR"
row tls_record         1 "$TLS_EXPR"
# P2: binary / zlib / ETF (sized to clear the boot floor).
row binary_parse       1 "$BINPARSE_EXPR"
row zlib_codec         1 "$ZLIB_EXPR"
row etf_roundtrip      1 "$ETF_EXPR"
# P3: timers + counters (counters run at +S1 and +S4 -- it is contention-shaped).
row timer_churn        1 "$TIMER_EXPR"
row counters_add       1 "$COUNTER_EXPR"
row counters_add       4 "$COUNTER_EXPR"

echo
echo "ratio = (DREAM - DREAM_boot@S) / (CBEAM - CBEAM_boot@S), lower is better."
echo "Read ins WITH cyc. OTP +sbwt none at every S; DREAM default parking. REPEAT=$REPEAT."
echo "Networking rows are a bulk stream over one connection (COUNT=50, large packets;"
echo "the old eval-path COUNT ceiling is gone post-#48 -- COUNT=50 is the row definition)."

exit "$fail"
