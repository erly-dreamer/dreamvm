#!/usr/bin/env bash
# Boundary matrix measurement. instructions:u via perf stat -r5, two-point
# subtraction over the loop count to isolate per-op instructions and remove
# fixed boot + the single eval-call entry tax.
set -uo pipefail
SCR="/tmp/claude-1000/-home-devuser-projects-dreamvm/a9ac945d-36f2-45d0-82f3-ccde5650cdb7/scratchpad"
DREAM=/home/devuser/projects/dreamvm/target/release/dreamvm
ERL="$HOME/.local/share/mise/installs/erlang/29.0.1/bin/erl"
FIX="$SCR/fix"
M5="$HOME/dream-m5floor-disk/release/m5floor"
REPS=5

# mean instructions:u for a command (args after the tmpfile)
ins() {
  local out; out="$(mktemp)"
  perf stat -x, -r "$REPS" -e instructions:u -o "$out" -- "$@" >/dev/null 2>&1
  awk -F, '$3 ~ /instructions/ {print $1; exit}' "$out"
  rm -f "$out"
}

# two-point per-op: label, count1, count2, then command template using @N
perop() {
  local label="$1" n1="$2" n2="$3"; shift 3
  local c1=() c2=() a
  for a in "$@"; do c1+=("${a//@N/$n1}"); c2+=("${a//@N/$n2}"); done
  local i1 i2
  i1="$(ins "${c1[@]}")"; i2="$(ins "${c2[@]}")"
  awk -v l="$label" -v i1="$i1" -v i2="$i2" -v n1="$n1" -v n2="$n2" \
    'BEGIN{ printf "%-34s n=%-9s->%-9s  i1=%-16.0f i2=%-16.0f  per_op=%.1f\n", l, n1, n2, i1, i2, (i2-i1)/(n2-n1) }'
}

dream_eval() { "$DREAM" erl +S1 -noshell -pa "$FIX" -eval "$1"; }
otp_eval()   { "$ERL" +S1 +sbwt none -noshell -pa "$FIX" -eval "$1"; }

echo "### M5 raw floor (native, no VM)"
perop "M5 body_rust/iter"       20000000 40000000 "$M5" body @N
perop "M5 fncall/call"          20000000 40000000 "$M5" fncall @N
perop "M5 oneshot RTT/rtt"        200000   400000 "$M5" oneshot @N
perop "M5 oneshotbody M=2000/rtt"  50000   150000 "$M5" oneshotbody @N 2000

echo "### body cost per kernel-iter (BEAM), two-point over M at N=1"
perop "body DREAM/iter"          5000000 10000000 "$DREAM" erl +S1 -noshell -pa "$FIX" -eval 'R=bodykernel:run(1,@N),io:format("~p~n",[R]),erlang:halt(0).'
perop "body OTP/iter"            5000000 10000000 "$ERL" +S1 +sbwt none -noshell -pa "$FIX" -eval 'R=bodykernel:run(1,@N),io:format("~p~n",[R]),erlang:halt(0).'

echo "### M1 pure hop (gen_server:call, body~=0)"
perop "M1 DREAM hop/call"         100000   300000 "$DREAM" erl +S1 -noshell -pa "$FIX" -eval 'R=ping_pong_bench:run(@N),io:format("~p~n",[R]),erlang:halt(0).'
perop "M1 OTP hop/call"           100000   300000 "$ERL" +S1 +sbwt none -noshell -pa "$FIX" -eval 'R=ping_pong_bench:run(@N),io:format("~p~n",[R]),erlang:halt(0).'

echo "### M1-with-body validation point (M=2000 kernel iters in handle_call)"
perop "bodygs DREAM M=2000/call"   20000    60000 "$DREAM" erl +S1 -noshell -pa "$FIX" -eval 'R=bodygs:run(@N,2000),io:format("~p~n",[R]),erlang:halt(0).'
perop "bodygs OTP M=2000/call"     20000    60000 "$ERL" +S1 +sbwt none -noshell -pa "$FIX" -eval 'R=bodygs:run(@N,2000),io:format("~p~n",[R]),erlang:halt(0).'
echo "DONE"
