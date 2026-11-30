#!/usr/bin/env bash
#
# perf-subsystems.sh -- compare networking, codec, timer, and counter paths on
# DREAM and the pinned OTP release.
#
# Each row drives both VMs through `erl -noshell -eval` with the same input and
# checks one comparable answer before measuring it. Boot counters are measured
# separately for each VM and scheduler count, then subtracted from the row.
#
# The report prints instruction and cycle ratios plus the boot share. Read both
# counters; instructions are more stable under incidental host load, while a
# larger cycle gap can point to allocation or cache stalls.
#
# CROSS-VM COMPARABILITY RULES (quiet host, pinned cores, frozen release binaries)
#   - OTP runs `+S N +sbwt none` (busy-wait off; unpinned busy-wait inflates
#     OTP cycles). DREAM runs its default config (idle workers park).
#   - Boot subtraction per (VM, +S level); counters subtract linearly.
#   - Keep a row's workload well above its boot instructions or the
#     subtraction noise dominates; the rig prints the boot share and flags a
#     boot-dominated row instead of silently reporting a bad ratio.
#
#   NETWORKING SIZING: socket and TLS rows stream one-way over one connection.
#   COUNT=50 remains the row definition so new samples compare with the retained
#   baselines. Change packet size for bulk throughput; use a separate row when
#   measuring per-frame overhead.
#
# USAGE
#   scripts/perf-subsystems.sh                      # default row set
#   REPEAT=7 scripts/perf-subsystems.sh
#   SUBSYSTEM_ROWS=counters_add scripts/perf-subsystems.sh
#   SUBSYSTEM_ROWS=etf_roundtrip ETF_ITERS=1 REPEAT=1 scripts/perf-subsystems.sh
#   SUBSYSTEM_ROWS=etf_encode,etf_decode ETF_ITERS=500 REPEAT=3 scripts/perf-subsystems.sh
#   SUBSYSTEM_ROWS=all scripts/perf-subsystems.sh  # include ETF phase controls
#   CPU_SET_S1=0 CPU_SET_S4=0-3 scripts/perf-subsystems.sh
#   SUBSYSTEM_RAW_DIR=/path/to/raw scripts/perf-subsystems.sh
#   DREAMVM_BIN=/path/dreamvm scripts/perf-subsystems.sh
#   SOCK_COUNT=40 ETF_ITERS=2000 ... (per-row size overrides, see below)
#
# EXIT STATUS
#   0 all rows ran with matching answers; 1 a correctness mismatch or a failed
#   run (the row is reported, the sweep continues).

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ROOT_PHYSICAL="$(cd "$ROOT" && pwd -P)"
cd "$ROOT"

DREAMVM_BIN="${DREAMVM_BIN:-$ROOT/target/release/dreamvm}"
REPEAT="${REPEAT:-5}"
DEFAULT_SUBSYSTEM_ROWS="socket_recv_binary socket_recv_list tls_record binary_parse zlib_codec etf_roundtrip timer_churn counters_add"
SUBSYSTEM_ROWS="${SUBSYSTEM_ROWS:-$DEFAULT_SUBSYSTEM_ROWS}"
FIXTURES="$ROOT/crates/dreamvm-test-support/fixtures"

# Resolve the pinned OTP install through mise so an OTP bump does not require
# hand-editing this path (mise reads the repo's erlang pin).
MISE_OTP="$(mise where erlang 2>/dev/null)"
ERL="$MISE_OTP/bin/erl"

EVENTS="task-clock:u,cycles:u,instructions:u"

# Per-row sizes are environment-overridable. Defaults aim to keep the measured
# workload well above the boot floor. The report flags boot-dominated rows.
SOCK_PKTSIZE="${SOCK_PKTSIZE:-1200000}" # bytes per packet (50 x ~1.2 MB = 60 MiB)
SOCK_COUNT="${SOCK_COUNT:-50}"          # frames in the single connection (<= 50)
TLS_PKTSIZE="${TLS_PKTSIZE:-786432}"    # bytes per ssl:send (40 x 768 KiB = 30 MiB)
TLS_COUNT="${TLS_COUNT:-40}"            # records in the single connection (<= 50)
BINPARSE_BYTES="${BINPARSE_BYTES:-1048576}"
BINPARSE_ITERS="${BINPARSE_ITERS:-200}"
ZLIB_BYTES="${ZLIB_BYTES:-262144}"
ZLIB_CHUNK="${ZLIB_CHUNK:-16384}"
ZLIB_ITERS="${ZLIB_ITERS:-80}"
ETF_ITERS="${ETF_ITERS:-500}"
# The timer fixture assumes it can arm TIMER_N timers and build its reference
# list before a fixed 300 ms deadline. Raise TIMER_N only with a matching
# fixture deadline, or the correctness check measures setup lateness instead of
# timer churn.
TIMER_N="${TIMER_N:-200000}"
COUNTER_WORKERS="${COUNTER_WORKERS:-4}"
COUNTER_PER="${COUNTER_PER:-3000000}"
# Ordinary DREAM worker births select online scheduler homes. The +S4 row
# can therefore exercise shared-counter contention across owners. Establish
# actual placement and CPU/time scaling from the measured run before claiming
# a scaling benefit; configured scheduler count alone does not prove one.
CPU_SET_S1="${CPU_SET_S1:-}"
CPU_SET_S4="${CPU_SET_S4:-}"

ALL_ROWS="$DEFAULT_SUBSYSTEM_ROWS etf_encode etf_decode"

row_enabled() { # <name>
    local name="$1" selected
    for selected in ${SUBSYSTEM_ROWS//,/ }; do
        [[ "$selected" == "all" || "$selected" == "$name" ]] && return 0
    done
    return 1
}

for selected in ${SUBSYSTEM_ROWS//,/ }; do
    if [[ "$selected" != "all" && " $ALL_ROWS " != *" $selected "* ]]; then
        echo "error: unknown SUBSYSTEM_ROWS entry '$selected'" >&2
        echo "available rows: $ALL_ROWS" >&2
        exit 1
    fi
done

if row_enabled etf_roundtrip || row_enabled etf_encode || row_enabled etf_decode; then
    if [[ ! "$ETF_ITERS" =~ ^[1-9][0-9]*$ ]]; then
        echo "error: ETF_ITERS must be a positive integer for ETF rows" >&2
        exit 1
    fi
fi

[[ -x "$DREAMVM_BIN" ]] || { echo "error: DREAM binary not found at $DREAMVM_BIN" >&2; exit 1; }
[[ -n "$MISE_OTP" && -x "$ERL" ]] || { echo "error: pinned mise erlang not found (mise where erlang -> '$MISE_OTP'); run 'mise install'" >&2; exit 1; }
command -v perf >/dev/null || { echo "error: perf not available" >&2; exit 1; }
if row_enabled tls_record; then
    command -v openssl >/dev/null || { echo "error: openssl not available (needed for the TLS row cert)" >&2; exit 1; }
fi
if [[ -n "$CPU_SET_S1$CPU_SET_S4" ]]; then
    command -v taskset >/dev/null || { echo "error: taskset not available" >&2; exit 1; }
fi

fail=0
SUBSYSTEM_RAW_DIR="${SUBSYSTEM_RAW_DIR:-}"
if [[ -n "$SUBSYSTEM_RAW_DIR" ]]; then
    # Validate the canonical destination, then create exactly that path.
    raw_parent="$(realpath -m -- "$SUBSYSTEM_RAW_DIR")"
    case "$raw_parent/" in
        "$ROOT_PHYSICAL/"*)
            echo "error: SUBSYSTEM_RAW_DIR must be outside the repository" >&2
            exit 1
            ;;
    esac
    mkdir -p -- "$raw_parent"
    tmp="$(mktemp -d "$raw_parent/run.XXXXXXXX")"
    trap 'echo "subsystem raw outputs retained at: $tmp" >&2' EXIT
else
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
fi

# Stage ONLY the subsystem fixtures into an isolated ebin. The flat fixtures
# dir also holds kernel-colliding stubs (for example global.beam, a
# fiber-resolver fixture); putting the whole dir on the code path shadows the
# kernel's own module during boot. On OTP `-pz` (append) keeps the kernel ebin
# ahead of appended dirs, but DREAM's `erl` consults `-pz` dirs before its
# embedded kernel, so the stub wins and global_name_server fails to start.
# Staging the subsys_*.beam alone keeps every VM's kernel intact.
SUBSYS_EBIN="$tmp/ebin"
mkdir -p "$SUBSYS_EBIN"
cp "$FIXTURES"/subsys_*.beam "$SUBSYS_EBIN"/

# A throwaway self-signed cert for the TLS row, minted once per rig run. Not
# committed. It lives in $tmp, so it is removed on exit unless SUBSYSTEM_RAW_DIR
# retains that directory. RSA-2048 loads on both OTP's ssl and DREAM's
# rustls-backed listener.
CERT="$tmp/cert.pem"
KEY="$tmp/key.pem"
if row_enabled tls_record; then
    openssl req -x509 -newkey rsa:2048 -keyout "$KEY" -out "$CERT" -days 2 -nodes \
        -subj "/CN=localhost" >/dev/null 2>&1 \
        || { echo "error: openssl could not mint the TLS cert" >&2; exit 1; }
fi

cpu_set() { # <schedulers>
    local variable="CPU_SET_S$1"
    printf '%s' "${!variable:-}"
}

run_vm() { # <schedulers> <cmd...>
    local s="$1" cpus; shift
    cpus="$(cpu_set "$s")"
    if [[ -n "$cpus" ]]; then
        taskset -c "$cpus" "$@"
    else
        "$@"
    fi
}

# Every measured run is bounded like the correctness runs; a hung VM fails its
# row (or the boot baseline) instead of stalling the sweep.
run_counters() { # <outfile> <schedulers> <cmd...>
    local out="$1" s="$2" cpus; shift 2
    cpus="$(cpu_set "$s")"
    if [[ -n "$cpus" ]]; then
        perf stat -x, -r "$REPEAT" -e "$EVENTS" -o "$out" -- \
            timeout --kill-after=10 120 taskset -c "$cpus" "$@" >/dev/null 2>&1
    else
        perf stat -x, -r "$REPEAT" -e "$EVENTS" -o "$out" -- \
            timeout --kill-after=10 120 "$@" >/dev/null 2>&1
    fi
}

counter() { # <file> <event-prefix>
    # Hybrid CPUs (separate cpu_core/cpu_atom PMUs) emit one row per PMU
    # for the same logical event; sum the numeric rows and skip
    # "<not counted>" so the total is scheduling-independent. A row that ran
    # under 99% of the time was multiplexed and is rejected. The running
    # percentage is field 5, or field 6 when perf puts the repeat variance
    # (a trailing-% field) before the runtime.
    awk -F, -v ev="$2" '
        $3 ~ ev && $1 ~ /^[0-9]/ {
            p = ($6 ~ /%$/ || $4 !~ /%$/) ? $5 : $6
            sub(/%$/, "", p)
            if (p !~ /^[0-9]+(\.[0-9]*)?$/ || p + 0 < 99 || p + 0 > 100) bad = 1
            s += $1; found = 1
        }
        END {
            if (bad) { print "error: multiplexed or unparsable perf row for " ev > "/dev/stderr"; exit 1 }
            if (!found) exit 1
            if (s == int(s)) printf "%.0f\n", s
            else printf "%.2f\n", s
        }' "$1"
}

dream_eval() { # <s> <expr>
    run_vm "$1" timeout --kill-after=10 120 "$DREAMVM_BIN" erl +S "$1" -noshell \
        -pz "$SUBSYS_EBIN" -eval "$2"
}

otp_eval() { # <s> <expr>
    run_vm "$1" timeout --kill-after=10 120 "$ERL" +S "$1" +sbwt none -noshell \
        -pz "$SUBSYS_EBIN" -eval "$2"
}

# --- per-S boot baselines --------------------------------------------------
declare -A DBI DBC CBI CBC
S_LEVELS="1 4"
echo "boot baselines per +S level (subtracted from same-S rows):"
for s in $S_LEVELS; do
    run_counters "$tmp/dboot_$s" "$s" "$DREAMVM_BIN" erl +S "$s" -noshell -eval 'halt(0).'
    run_counters "$tmp/cboot_$s" "$s" "$ERL" +S "$s" +sbwt none -noshell -eval 'halt(0).'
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
    row_enabled "$name" || return 0
    local d_out="$tmp/${name}_d" c_out="$tmp/${name}_c"

    local d_ans c_ans
    d_ans="$(dream_eval "$s" "$expr" 2>/dev/null | tail -1)" || d_ans="DREAM-RUN-FAILED"
    c_ans="$(otp_eval "$s" "$expr" 2>/dev/null | tail -1)" || c_ans="OTP-RUN-FAILED"
    if [[ -z "$d_ans" || "$d_ans" != "$c_ans" ]]; then
        echo "$name @ +S$s: CORRECTNESS MISMATCH dream='$d_ans' otp='$c_ans' -- row skipped"
        fail=1
        return
    fi

    run_counters "$d_out" "$s" "$DREAMVM_BIN" erl +S "$s" -noshell \
        -pz "$SUBSYS_EBIN" -eval "$expr" \
        || { echo "$name @ +S$s: dream perf run failed"; fail=1; return; }
    run_counters "$c_out" "$s" "$ERL" +S "$s" +sbwt none -noshell \
        -pz "$SUBSYS_EBIN" -eval "$expr" \
        || { echo "$name @ +S$s: otp perf run failed"; fail=1; return; }

    local d_i c_i d_c c_c
    {
        d_i="$(counter "$d_out" instructions)" && c_i="$(counter "$c_out" instructions)" \
            && d_c="$(counter "$d_out" cycles)" && c_c="$(counter "$c_out" cycles)"
    } || { echo "$name @ +S$s: perf counters missing or multiplexed -- row skipped"; fail=1; return; }

    awk -v n="$name @ +S$s" \
        -v di="$d_i" -v ci="$c_i" -v dc="$d_c" -v cc="$c_c" \
        -v dbi="${DBI[$s]}" -v cbi="${CBI[$s]}" -v dbc="${DBC[$s]}" -v cbc="${CBC[$s]}" '
    function fmt(v) { return sprintf("%.3fB", v / 1e9) }
    function pct(b, t) { return sprintf("%.0f%%", 100 * b / t) }
    BEGIN {
        ndi = di - dbi; nci = ci - cbi; ndc = dc - dbc; ncc = cc - cbc
        if (ndi <= 0 || ndc <= 0 || nci <= 0 || ncc <= 0) {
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
ETF_ENCODE_EXPR="io:format(\"~p~n\", [subsys_etf:encode_only($ETF_ITERS)]), halt(0)."
ETF_DECODE_EXPR="io:format(\"~p~n\", [subsys_etf:decode_only($ETF_ITERS)]), halt(0)."
TIMER_EXPR="io:format(\"~p~n\", [subsys_timers:run($TIMER_N)]), halt(0)."
COUNTER_EXPR="io:format(\"~p~n\", [subsys_counters:run($COUNTER_WORKERS, $COUNTER_PER)]), halt(0)."

# Networking: bulk stream over one connection.
row socket_recv_binary 1 "$SOCK_BIN_EXPR"
row socket_recv_list   1 "$SOCK_LIST_EXPR"
row tls_record         1 "$TLS_EXPR"
# Binary and codec paths.
row binary_parse       1 "$BINPARSE_EXPR"
row zlib_codec         1 "$ZLIB_EXPR"
row etf_roundtrip      1 "$ETF_EXPR"
# Opt-in phase controls use the same term. The decoder row includes one
# encoding pass to prepare its immutable input binary.
row etf_encode         1 "$ETF_ENCODE_EXPR"
row etf_decode         1 "$ETF_DECODE_EXPR"
# Timers and counters. Compare the same counter workload at +S1 and +S4;
# qualify the wider row with actual owner placement and scaling evidence.
row timer_churn        1 "$TIMER_EXPR"
row counters_add       1 "$COUNTER_EXPR"
row counters_add       4 "$COUNTER_EXPR"

echo
echo "ratio = (DREAM - DREAM_boot@S) / (CBEAM - CBEAM_boot@S), lower is better."
echo "Read instruction and cycle ratios together. OTP uses +sbwt none; DREAM uses default parking."
echo "REPEAT=$REPEAT."
echo "SUBSYSTEM_ROWS=$SUBSYSTEM_ROWS."
echo "CPU_SET_S1=${CPU_SET_S1:-unrestricted}; CPU_SET_S4=${CPU_SET_S4:-unrestricted}."
echo "Networking rows are a bulk stream over one connection (COUNT=50, large packets;"
echo "COUNT=50 is the retained row definition for comparisons)."

exit "$fail"
