-module(pending_trap_resume).
-export([run/0]).
run() -> test:trap_bif().
