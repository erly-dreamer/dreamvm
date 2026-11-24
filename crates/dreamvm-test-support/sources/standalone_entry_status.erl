-module(standalone_entry_status).
-export([halt_default/0, halt_zero/0, halt_nonzero/0, integer_exit/0]).

halt_default() -> erlang:display(before_halt), halt().
halt_zero() -> erlang:display(before_halt), halt(0).
halt_nonzero() -> erlang:display(before_halt), halt(17).
integer_exit() -> exit(17).
