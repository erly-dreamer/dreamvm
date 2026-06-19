%% Callee half of the cross-module-tail `dbg:tpl` trace regression.
%%
%% `tpl_xmod_driver:drive/1` reaches `step/1` here via a CROSS-MODULE TAIL call
%% (`tpl_xmod_driver:drive(N) -> tpl_xmod_callee:step(N)` compiles to
%% `call_ext_only`). A `[local]` trace pattern on `{tpl_xmod_callee, step, 1}`
%% must fire on that tail call exactly as OTP's local breakpoint does. See
%% `crates/dreamvm-sched/tests/tpl_tail_call_oracle.rs` for the full rationale.
-module(tpl_xmod_callee).
-export([step/1]).

step(N) when N > 0 -> positive;
step(N) when N =:= 0 -> zero;
step(N) when N < 0 -> negative.
