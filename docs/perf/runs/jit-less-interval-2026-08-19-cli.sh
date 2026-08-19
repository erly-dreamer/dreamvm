#!/usr/bin/env bash
# The user-visible CLI latency side of E6: a short Elixir one-liner and an
# Erlang one-liner, where the JIT is known to be suppressed by module-load
# epoch clears. Same three arms.
set -uo pipefail
set -f
BIN_JIT=/home/devuser/dream-slot-2-disk/e6/dreamvm-jit
BIN_NOJIT=/home/devuser/dream-slot-2-disk/e6/dreamvm-nojit
EVENTS=task-clock:u,cycles:u,instructions:u
ROUNDS="${ROUNDS:-5}"
OUT="${OUT:-/home/devuser/dream-slot-2-disk/e6/cli-samples.tsv}"
bin_for() { case "$1" in nojit) echo "$BIN_NOJIT" ;; *) echo "$BIN_JIT" ;; esac; }
hot_for() { case "$1" in deny)  echo "4294967295" ;; *) echo "" ;; esac; }
counter() {
    awk -F, -v ev="$2" '
        $3 ~ ev && $1 ~ /^[0-9]/ { s += $1; found = 1 }
        END { if (!found) exit 1; if (s == int(s)) printf "%.0f\n", s; else printf "%.4f\n", s }' "$1"
}
tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
printf 'round\tworkload\tarm\tstart_iso\tend_iso\tinstructions\tcycles\ttask_clock_ms\tloadavg1\n' > "$OUT"
for ((r = 1; r <= ROUNDS; r++)); do
    for w in elixir_oneliner erl_oneliner; do
        for arm in jit deny nojit; do
            la="$(awk '{print $1}' /proc/loadavg)"; t0="$(date -Is)"
            case "$w" in
            elixir_oneliner)
                DREAM_JIT_HOTNESS="$(hot_for "$arm")" perf stat -x, -r 1 -e "$EVENTS" -o "$tmp/s" -- \
                    "$(bin_for "$arm")" elixir -e 'IO.puts(Enum.sum(1..100))' >/dev/null 2>&1 ;;
            erl_oneliner)
                DREAM_JIT_HOTNESS="$(hot_for "$arm")" perf stat -x, -r 1 -e "$EVENTS" -o "$tmp/s" -- \
                    "$(bin_for "$arm")" erl -noshell -eval 'io:format("~p~n", [lists:sum(lists:seq(1,100))]), erlang:halt(0).' >/dev/null 2>&1 ;;
            esac
            t1="$(date -Is)"
            i="$(counter "$tmp/s" instructions)" || i=NA
            c="$(counter "$tmp/s" cycles)" || c=NA
            t="$(counter "$tmp/s" task-clock)" || t=NA
            printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$r" "$w" "$arm" "$t0" "$t1" "$i" "$c" "$t" "$la" >> "$OUT"
            echo "r$r $w $arm ins=$i task=$t la=$la"
        done
    done
done
echo "done -> $OUT"
