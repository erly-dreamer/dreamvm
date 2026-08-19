#!/usr/bin/env bash
# e6b-app.sh -- JIT-less comparator for the maintained APPLICATION COMPILER rows.
#
# Same three-arm method as docs/perf/runs/jit-less-interval-2026-08-19.md:
#   jit    default binary, shipped hotness threshold 8
#   deny   THE SAME binary with DREAM_JIT_HOTNESS=4294967295 (admits nothing)
#   nojit  a second binary built without the `unsafe-jit` feature at all
#   oracle the mise-pinned host Elixir/OTP (Mix row only; the EEx and Plug rows
#          are DREAM-only on the status page and stay that way here)
#
# Rows:
#   eex200 / eex0        scripts/perf-elixir-compiler.exs at 200 and 0 expressions,
#                        the second being the matched same-launcher control.
#   plug / plug0         Code.compile_file("lib/plug/debugger.ex") from the locked
#                        Plug tree, and its matched control.
#   mixrebuild / mixnoop fresh-VM plug_bandit app rebuild and its no-op control,
#                        perf-macro.sh's subjects measured with instructions:u
#                        instead of wall, because the host is not quiet.
set -uo pipefail

ROOT=/home/devuser/projects/dreamvm/.claude/agent-pool/slot-2
E=/home/devuser/dream-slot-2-disk/e6b
BIN_JIT=$E/dreamvm-jit
BIN_NOJIT=$E/dreamvm-nojit
OTP_ROOT="$(cd "$ROOT" && mise where erlang)"
ELIXIR_ROOT="$(cd "$ROOT" && mise where elixir)"
ELIXIR_BIN="$ELIXIR_ROOT/bin"
PHOENIX_APP="$ROOT/acceptance/phoenix_app"
PLUG_DIR="$PHOENIX_APP/deps/plug"
FIXTURE_ROOT="$ROOT/crates/dreamvm-cli/tests/fixtures/plug_bandit"
EVENTS=task-clock:u,cycles:u,instructions:u
ROUNDS="${ROUNDS:-3}"
ARMS="${ARMS:-jit deny nojit}"
OUT="${OUT:-$E/app-samples.tsv}"
SCRATCH="${SCRATCH:-$E/app-scratch}"
SAMPLE_TIMEOUT="${SAMPLE_TIMEOUT:-3600}"
ROWS="${ROWS:-eex0 eex200 plug0 plug mixnoop mixrebuild}"
VM_OPTIONS="+fnu +S 1:1"

for p in "$BIN_JIT" "$BIN_NOJIT" "$ELIXIR_BIN/elixir"; do
    [[ -x "$p" ]] || { echo "missing $p" >&2; exit 1; }
done
[[ -f "$PLUG_DIR/lib/plug/debugger.ex" ]] || { echo "missing plug tree" >&2; exit 1; }
[[ -d "$PHOENIX_APP/_build/prod/lib" ]] || { echo "missing phoenix_app _build/prod/lib" >&2; exit 1; }

# --- one-time plug_bandit provisioning with the pinned oracle ---------------
APP="$SCRATCH/plug_bandit"
if [[ ! -d "$APP/_build" ]]; then
    rm -rf "$APP"; mkdir -p "$APP"
    cp -r "$FIXTURE_ROOT/." "$APP/"
    rm -rf "$APP/_build" "$APP/deps"
    ( cd "$APP" && PATH="$OTP_ROOT/bin:$ELIXIR_BIN:$PATH" ELIXIR_ERL_OPTIONS="$VM_OPTIONS" \
        HEX_OFFLINE=1 MIX_ENV=dev "$ELIXIR_BIN/elixir" "$ELIXIR_BIN/mix" deps.get ) >/dev/null 2>&1 \
        || { echo "offline deps.get failed" >&2; exit 1; }
    ( cd "$APP" && PATH="$OTP_ROOT/bin:$ELIXIR_BIN:$PATH" ELIXIR_ERL_OPTIONS="$VM_OPTIONS" \
        HEX_OFFLINE=1 MIX_ENV=dev "$ELIXIR_BIN/elixir" "$ELIXIR_BIN/mix" compile --verbose ) >/dev/null 2>&1 \
        || { echo "offline provisioning compile failed" >&2; exit 1; }
fi
APP_BUILD_DIR="$APP/_build/dev/lib/plug_bandit"
APP_EBIN="$APP_BUILD_DIR/ebin"
[[ -d "$APP_EBIN" ]] || { echo "provisioning left no $APP_EBIN" >&2; exit 1; }
APP_SOURCES="$(find "$APP/lib" -type f -name '*.ex' | wc -l | tr -d ' ')"
REF_SET="$(cd "$APP_EBIN" && find . -maxdepth 1 -type f | sort | tr '\n' ' ')"

PLUG_EXPR='expected = :"Elixir.Plug.Debugger"; mods = Code.compile_file("lib/plug/debugger.ex"); IO.puts("modules=#{length(mods)} exact=#{Enum.map(mods, &elem(&1, 0)) == [expected]} beam_bytes=#{byte_size(elem(hd(mods), 1))}")'

bin_for() { case "$1" in nojit) echo "$BIN_NOJIT" ;; *) echo "$BIN_JIT" ;; esac; }
hot_for() { case "$1" in deny) echo "4294967295" ;; *) echo "" ;; esac; }

counter() {
    awk -F, -v ev="$2" '
        $3 ~ ev && $1 ~ /^[0-9]/ { s += $1; found = 1 }
        END { if (!found) exit 1; if (s == int(s)) printf "%.0f\n", s; else printf "%.4f\n", s }' "$1"
}

tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
printf 'round\trow\tarm\tstart_iso\tend_iso\tinstructions\tcycles\ttask_clock_ms\tloadavg1\tcheck\n' > "$OUT"

# sample <row> <arm> -> sets SAMPLE_CHECK, writes $tmp/s and $tmp/out
sample() {
    local row="$1" arm="$2" bin hot rc
    bin="$(bin_for "$arm")"; hot="$(hot_for "$arm")"
    SAMPLE_CHECK="?"
    case "$row" in
    eex0|eex200)
        local n=0; [[ "$row" == eex200 ]] && n=200
        ( cd "$ROOT" && DREAM_JIT_HOTNESS="$hot" ELIXIR_ERL_OPTIONS='+S 1:1' \
            perf stat -x, -r 1 -e "$EVENTS" -o "$tmp/s" -- \
            timeout "$SAMPLE_TIMEOUT" "$bin" elixir scripts/perf-elixir-compiler.exs "$n" ) >"$tmp/out" 2>&1
        grep -q "expressions=$n " "$tmp/out" && SAMPLE_CHECK="ok" || SAMPLE_CHECK="BAD"
        ;;
    plug0)
        ( cd "$PLUG_DIR" && DREAM_JIT_HOTNESS="$hot" ERL_LIBS="$PHOENIX_APP/_build/prod/lib" ELIXIR_ERL_OPTIONS='+S 1:1' \
            perf stat -x, -r 1 -e "$EVENTS" -o "$tmp/s" -- \
            timeout "$SAMPLE_TIMEOUT" "$bin" elixir -e 'IO.puts("control=plug")' ) >"$tmp/out" 2>&1
        grep -q 'control=plug' "$tmp/out" && SAMPLE_CHECK="ok" || SAMPLE_CHECK="BAD"
        ;;
    plug)
        ( cd "$PLUG_DIR" && DREAM_JIT_HOTNESS="$hot" ERL_LIBS="$PHOENIX_APP/_build/prod/lib" ELIXIR_ERL_OPTIONS='+S 1:1' \
            perf stat -x, -r 1 -e "$EVENTS" -o "$tmp/s" -- \
            timeout "$SAMPLE_TIMEOUT" "$bin" elixir -e "$PLUG_EXPR" ) >"$tmp/out" 2>&1
        SAMPLE_CHECK="BAD"
        grep -q 'modules=1 exact=true' "$tmp/out" && SAMPLE_CHECK="$(grep -o 'beam_bytes=[0-9]*' "$tmp/out" | head -1)"
        ;;
    mixnoop|mixrebuild)
        [[ "$row" == mixrebuild ]] && rm -rf "$APP_BUILD_DIR"
        if [[ "$arm" == oracle ]]; then
            ( cd "$APP" && PATH="$OTP_ROOT/bin:$ELIXIR_BIN:$PATH" ELIXIR_ERL_OPTIONS="$VM_OPTIONS" \
                HEX_OFFLINE=1 MIX_ENV=dev \
                perf stat -x, -r 1 -e "$EVENTS" -o "$tmp/s" -- \
                timeout "$SAMPLE_TIMEOUT" "$ELIXIR_BIN/elixir" "$ELIXIR_BIN/mix" compile --verbose ) >"$tmp/out" 2>&1
        else
            ( cd "$APP" && DREAM_JIT_HOTNESS="$hot" DREAM_OTP_ROOT="$OTP_ROOT" DREAM_ELIXIR_ROOT="$ELIXIR_ROOT" \
                ELIXIR_ERL_OPTIONS="$VM_OPTIONS" HEX_OFFLINE=1 MIX_ENV=dev \
                perf stat -x, -r 1 -e "$EVENTS" -o "$tmp/s" -- \
                timeout "$SAMPLE_TIMEOUT" "$bin" mix compile --verbose ) >"$tmp/out" 2>&1
        fi
        local now_set; now_set="$(cd "$APP_EBIN" 2>/dev/null && find . -maxdepth 1 -type f | sort | tr '\n' ' ')"
        if [[ "$now_set" != "$REF_SET" ]]; then SAMPLE_CHECK="ARTIFACT-SET-DIFF"
        elif [[ "$row" == mixrebuild ]]; then
            grep -Fq "Compiling $APP_SOURCES files (.ex)" "$tmp/out" && SAMPLE_CHECK="ok" || SAMPLE_CHECK="NO-REBUILD"
        else
            grep -Eq '^Compiling [1-9][0-9]* files? \(' "$tmp/out" && SAMPLE_CHECK="UNEXPECTED-COMPILE" || SAMPLE_CHECK="ok"
        fi
        ;;
    *) return 1 ;;
    esac
}

for ((r = 1; r <= ROUNDS; r++)); do
    for row in $ROWS; do
        arms="$ARMS"
        case "$row" in mixnoop|mixrebuild) arms="$ARMS oracle" ;; esac
        for arm in $arms; do
            la="$(awk '{print $1}' /proc/loadavg)"
            t_start="$(date -Is)"
            sample "$row" "$arm"
            i="$(counter "$tmp/s" instructions)" || i=NA
            c="$(counter "$tmp/s" cycles)" || c=NA
            t="$(counter "$tmp/s" task-clock)" || t=NA
            t_end="$(date -Is)"
            printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
                "$r" "$row" "$arm" "$t_start" "$t_end" "$i" "$c" "$t" "$la" "$SAMPLE_CHECK" >> "$OUT"
            echo "r$r $row $arm $t_start..$t_end ins=$i cyc=$c task=$t la=$la check=$SAMPLE_CHECK"
        done
    done
done
echo "done -> $OUT"
