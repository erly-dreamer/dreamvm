#!/usr/bin/env bash
set -uo pipefail
SCRATCH="/tmp/claude-1000/-home-devuser-projects-dreamvm/a9ac945d-36f2-45d0-82f3-ccde5650cdb7/scratchpad"
BIN="/home/devuser/projects/dreamvm/target/release/dreamvm"
ERL="$HOME/.local/share/mise/installs/erlang/29.0.1/bin/erl"
FIX="/home/devuser/projects/dreamvm/crates/dreamvm-test-fixtures/fixtures"
REPS=7

minins() { # -- cmd...
  shift
  local min="" v out
  for i in $(seq 1 $REPS); do
    out="$(perf stat -x, -e instructions:u -- "$@" 2>&1 >/dev/null || true)"
    v="$(printf '%s\n' "$out" | awk -F, '$3 ~ /instructions/ {print $1; exit}')"
    [[ -z "$v" ]] && continue
    if [[ -z "$min" || "$v" -lt "$min" ]]; then min="$v"; fi
  done
  echo "$min"
}

GN=300000     # resident gen_call hop (ping_pong_bench), matches perf-counters.sh
EN=400000     # eval-proxy rows

echo "REPS=$REPS  GENSERVER_N=$GN  EVAL_N=$EN"
echo "binary: $(ls -la $BIN | awk '{print $6,$7,$8}')"
echo

DBOOT=$(minins -- "$BIN" run "$FIX/fib.beam" fib:fib/1 1)
CBOOT=$(minins -- "$ERL" +S 1:1 +sbwt none -noshell -eval 'erlang:halt(0).')
echo "DREAM_BOOT=$DBOOT"
echo "OTP_BOOT=$CBOOT"
echo

echo "-- resident gen_call hop (ping_pong_bench:run) --"
D_GS=$(minins -- "$BIN" run "$FIX/ping_pong_bench.beam" ping_pong_bench:run/1 $GN --pa "$FIX" --pa "$FIX/otp")
C_GS=$(minins -- "$ERL" +S 1:1 +sbwt none -noshell -pa "$FIX" -pa "$FIX/otp" -eval "ping_pong_bench:run($GN), erlang:halt(0).")
echo "DREAM_GS=$D_GS"
echo "OTP_GS=$C_GS"
echo

echo "-- eval floor: monitored-exit (eval_hop_bench:run) --"
D_EV=$(minins -- "$BIN" run "$SCRATCH/eval_hop_bench.beam" eval_hop_bench:run/1 $EN --pa "$SCRATCH")
C_EV=$(minins -- "$ERL" +S 1:1 +sbwt none -noshell -pa "$SCRATCH" -eval "eval_hop_bench:run($EN), erlang:halt(0).")
echo "DREAM_EVAL=$D_EV"
echo "OTP_EVAL=$C_EV"
echo

echo "-- eval floor: send-reply/demonitor-flush (eval_hop_reply_bench:run) --"
D_RV=$(minins -- "$BIN" run "$SCRATCH/eval_hop_reply_bench.beam" eval_hop_reply_bench:run/1 $EN --pa "$SCRATCH")
C_RV=$(minins -- "$ERL" +S 1:1 +sbwt none -noshell -pa "$SCRATCH" -eval "eval_hop_reply_bench:run($EN), erlang:halt(0).")
echo "DREAM_REPLY=$D_RV"
echo "OTP_REPLY=$C_RV"
echo

python3 - "$DBOOT" "$CBOOT" "$D_GS" "$C_GS" "$D_EV" "$C_EV" "$D_RV" "$C_RV" "$GN" "$EN" <<'PY'
import sys
dboot,cboot,dgs,cgs,dev,cev,drv,crv,gn,en = map(int, sys.argv[1:])
def perhop(total, boot, n): return (total-boot)/n
d_gs=perhop(dgs,dboot,gn); c_gs=perhop(cgs,cboot,gn)
d_ev=perhop(dev,dboot,en); c_ev=perhop(cev,cboot,en)
d_rv=perhop(drv,dboot,en); c_rv=perhop(crv,cboot,en)
print("=== PER-HOP ins:u (boot-subtracted) ===")
print(f"resident gen_call hop   DREAM {d_gs:10.0f}   OTP {c_gs:9.0f}   D/OTP {d_gs/c_gs:5.2f}x")
print(f"eval floor (mon-exit)   DREAM {d_ev:10.0f}   OTP {c_ev:9.0f}   D/OTP {d_ev/c_ev:5.2f}x")
print(f"eval floor (send-reply) DREAM {d_rv:10.0f}   OTP {c_rv:9.0f}   D/OTP {d_rv/c_rv:5.2f}x")
print()
print("=== EVAL-FLOOR RATIO vs resident hop (the number 06-imports wants) ===")
print(f"DREAM eval(mon-exit)/resident   = {d_ev/d_gs:.2f}x")
print(f"DREAM eval(send-reply)/resident = {d_rv/d_gs:.2f}x")
print(f"OTP   eval(mon-exit)/resident   = {c_ev/c_gs:.2f}x")
print(f"OTP   eval(send-reply)/resident = {c_rv/c_gs:.2f}x")
print()
print("=== boot-share (subtraction noise check) ===")
print(f"DREAM: gs {dboot/dgs*100:.1f}%  eval {dboot/dev*100:.1f}%  reply {dboot/drv*100:.1f}%")
print(f"OTP:   gs {cboot/cgs*100:.1f}%  eval {cboot/cev*100:.1f}%  reply {cboot/crv*100:.1f}%")
PY
echo "DONE"
